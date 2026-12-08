//! The parsed `#[repository(..)]` configuration and its option types.

use quote::format_ident;
use syn::Ident;

/// Which of the generated CRUD routes the `mcp` key opts in as MCP tools.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum McpExpose {
    /// Bare `mcp`: all five CRUD routes (list/get/create/update/delete).
    All,
    /// `mcp = "read"`: only the read routes (list/get).
    Read,
}

/// The `on_delete` action for a `dependent(...)` association (issue #1369).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DependentAction {
    Destroy,
    DeleteAll,
    Nullify,
    Restrict,
}

impl DependentAction {
    /// The `::autumn_web::repository::DependentAction` variant token.
    pub(super) fn variant_ident(self) -> proc_macro2::Ident {
        let name = match self {
            Self::Destroy => "Destroy",
            Self::DeleteAll => "DeleteAll",
            Self::Nullify => "Nullify",
            Self::Restrict => "Restrict",
        };
        format_ident!("{name}")
    }
}

/// One `dependent(ChildRepository, fk = "col", on_delete = action)` clause on a
/// `#[repository]`. Threads the cascade action from the parent repository's
/// `delete_by_id` into the child repository's delete path.
#[derive(Clone)]
pub(super) struct DependentSpec {
    /// The child repository struct type (e.g. `PgCommentRepository`).
    pub(super) child_repo: syn::Path,
    /// The foreign-key column on the child table referencing the parent id.
    pub(super) fk: String,
    /// What to do with the children when the parent is deleted.
    pub(super) action: DependentAction,
}

#[allow(clippy::struct_excessive_bools)]
pub(crate) struct RepoConfig {
    pub(super) model_name: Ident,
    pub(super) table_name: String,
    pub(super) hooks_type: Option<Ident>,
    pub(super) commit_hooks: bool,
    pub(crate) api_path: Option<String>,
    /// Expose the generated CRUD routes as MCP tools (`mcp` / `mcp = "read"`).
    /// `None` = not opted in. Requires `api = "/path"`.
    #[cfg_attr(not(feature = "api"), allow(dead_code))]
    pub(crate) mcp_expose: Option<McpExpose>,
    /// The `authority_grant!` that governs the generated MCP tools
    /// (`grant = Path`). Requires `mcp`.
    #[cfg_attr(not(feature = "api"), allow(dead_code))]
    pub(crate) grant: Option<syn::Path>,
    // `policy` and `scope` only guard the generated `api` routes.
    #[cfg_attr(not(feature = "api"), allow(dead_code))]
    pub(crate) policy_type: Option<Ident>,
    #[cfg_attr(not(feature = "api"), allow(dead_code))]
    pub(crate) scope_type: Option<Ident>,
    pub(crate) cursor_key: Option<String>,
    /// Rust type of the `cursor_key` field (e.g. `autumn_web::time::Timestamp`).
    /// When provided the generated `cursor_page` emits a fully-typed two-part
    /// keyset filter.  When absent it falls back to an id-only cursor which is
    /// correct whenever `cursor_key` values are monotonically correlated with `id`.
    pub(super) cursor_key_type: Option<syn::Path>,
    /// Enable soft-delete mode: `delete_by_id` sets `deleted_at = now()` instead
    /// of issuing `DELETE FROM`, and all default finders filter out soft-deleted
    /// rows. Requires the model table to have a `deleted_at TIMESTAMP NULL` column.
    pub(crate) soft_delete: bool,
    /// Enable row-level multi-tenancy: automatically scopes all queries to the
    /// active tenant context.
    pub(super) tenant_scoped: bool,
    pub(crate) no_upsert_trait: bool,
    pub(super) searchable: bool,
    /// Enable automatic record version history. When `true`, every successful
    /// insert, update, and delete produces an immutable `VersionEntry` in
    /// `_autumn_version_history`. Generates a `Model::history(id, &mut db, filter)`
    /// associated function on the repository.
    pub(super) versioned: bool,
    /// Promote version history to a bitemporal, tamper-evident ledger (#1699).
    /// Implies `versioned`, so every write path that already appends a version
    /// entry also appends an immutable, hash-chained `LedgerRevision` carrying a
    /// full row snapshot. Requires `soft_delete`: a hard `DELETE` would erase the
    /// row the ledger reconstructs, and `purge` is not generated for a ledgered
    /// repository for the same reason.
    pub(super) ledgered: bool,
    /// Column supplying a ledger revision's **valid time**
    /// (`ledgered(valid_time = "effective_at")`). `None` — the default — means
    /// valid time equals transaction time: the fact became true when the
    /// database learned it.
    pub(super) ledger_valid_time: Option<String>,
    /// Snapshot schema version (`ledgered(schema_version = 2)`, #2326). Defaults
    /// to 1. A version above 1 is written into each new snapshot.
    pub(super) ledger_schema_version: u32,
    /// Function that converts an older snapshot
    /// (`ledgered(schema_version = 2, upcast = path)`, #2326).
    pub(super) ledger_upcast: Option<syn::Path>,
    /// When `true`, suppress the auto-generated `impl VersionedRecord for Model`.
    /// Use this when the model already has a hand-written `VersionedRecord`
    /// implementation (custom serialization, non-`i64` primary key, etc.) to
    /// avoid the duplicate-impl compile error (E0119).
    pub(super) no_versioned_record_impl: bool,
    /// Pin generated read-only methods to the primary pool even when a read
    /// replica is configured (#971). Use for read-after-write-sensitive
    /// aggregates that cannot tolerate replication lag.
    pub(super) primary_reads: bool,
    /// `boundary = Type`: the repository connects as the Postgres role of this
    /// `Boundary`, through `AppState::pool_for`. Implies `primary_reads`: a read
    /// replica connects as the owner, not as the role.
    pub(super) boundary: Option<syn::Path>,
    /// When `true`, the generated `FromRequestParts` resolves the tenant → shard
    /// automatically so handlers can extract the repository directly without a
    /// [`ShardedDb`] extractor. Requires shards to be configured in `[[database.shards]]`.
    /// Works with `tenant_scoped` for per-tenant routing and `across_tenants` for
    /// cross-shard fan-out reads. (issue #1209)
    pub(super) sharded: bool,
    pub(super) broadcasts: bool,
    pub(super) broadcast_topic: Option<String>,
    pub(super) broadcast_render: Option<syn::Path>,
    pub(super) broadcast_container: Option<String>,
    pub(super) generated_internal_hooks: bool,
    /// `dependent(...)` association clauses (issue #1369). When non-empty,
    /// `delete_by_id` runs a transactional, soft-delete-aware, hook-firing
    /// cascade over these child associations before deleting the parent.
    pub(super) dependents: Vec<DependentSpec>,
    /// Opt-in (`validate_on_update = fetch`) merged-model validation on the
    /// no-hooks blind update path (issue #1801). When `true`, the generated
    /// `update` validates the effective merged model (existing row ∪ patch)
    /// via `from_patch` in every branch, loading the current row first on the
    /// otherwise-blind no-lock sub-branches. When `false` (default) the blind
    /// path stays byte-for-byte as before: no extra SELECT, no validation.
    pub(super) validate_on_update_fetch: bool,
    /// Name of the per-record owner column (a `users` foreign key such as
    /// `user_id`/`author_id`) when the repository is owner-scoped (issue #1841).
    /// `None` (the default) emits nothing extra: every existing `#[repository]`
    /// is unaffected. `Some(col)` additionally emits owner-filtered
    /// `list_scoped(owner_id, ..)` and (when `searchable`) `search_page_scoped(
    /// owner_id, ..)` methods so an owner-scoped index/search never returns other
    /// users' rows. The column may be `BigInt` or `Nullable<BigInt>`; a nullable
    /// owner never matches NULL (unowned) rows, which is the intended semantics.
    pub(super) owner_column: Option<String>,
    /// `retention(...)` declarative data-retention policy (issue #1342).
    /// `None` (the default) emits nothing extra: every existing `#[repository]`
    /// is unaffected — retention is opt-in.
    pub(crate) retention: Option<RetentionSpec>,
    /// `position` / `position(column = "...", scope = "...")` — ordered-list
    /// support (issue #1358). `None` (the default) emits nothing extra.
    /// `Some` generates `move_to`/`move_before`/`move_after`/`move_up`/
    /// `move_down` inherent methods that maintain a contiguous `0..len-1`
    /// ordering over `column` (default `"position"`), scoped to `scope` when
    /// given (a sibling foreign-key column) or over the whole table
    /// otherwise. Insert-time assignment and delete-time compaction are
    /// handled by database triggers the migration emits (see
    /// `autumn-cli`'s `position_triggers_up_sql_for`), not by this macro —
    /// so they apply uniformly to every insert/delete path, not just the
    /// generated repository's.
    pub(super) position: Option<PositionSpec>,
    /// `invalidates(path::to::cached_fn, ...)` — cache-coherence invalidation
    /// edges declared for **every** write method on this repository (#1716).
    /// Each path names a `#[cached]` function; the macro rewrites its last
    /// segment to the generated id/invalidator companions, so rustc — not a
    /// string table — proves the target is a real cached read.
    pub(super) invalidates: Vec<syn::Path>,
    /// `acknowledge_stale = "reason"` — opt every write on this repository out
    /// of the coherence gate (#1716). The reason is mandatory and non-blank so
    /// the escape hatch always carries its justification into the manifest.
    pub(super) acknowledge_stale: Option<String>,
    /// Set after the trait is parsed: the repository declares at least one
    /// invalidation edge, at trait or method level (#3056). Each write then
    /// invalidates after it commits.
    pub(super) declared_invalidation_edges: bool,
}

/// Per-method cache-coherence overrides read off the declared trait (#1716).
///
/// Populated from `#[invalidates(...)]` / `#[acknowledge_stale(reason = "…")]`
/// on a trait method. The macro regenerates the trait from scratch, so these
/// attributes are consumed here and never reach the emitted code.
#[derive(Default)]
pub(super) struct MethodCoherence {
    pub(super) invalidates: Vec<syn::Path>,
    pub(super) acknowledge_stale: Option<String>,
}

/// Parsed `position(...)` clause (issue #1358). See [`RepoConfig::position`].
#[derive(Clone, Debug)]
pub(super) struct PositionSpec {
    /// The `i64`/`BIGINT` ordering column. Defaults to `"position"` when the
    /// bare `position` flag is used with no explicit `column = "..."`.
    pub(super) column: String,
    /// The sibling foreign-key column (`i64`) this ordering is scoped to,
    /// when given. `None` means a single sequence over the whole table.
    pub(super) scope: Option<String>,
}

/// Parsed `retention(...)` clause (issue #1342).
///
/// At least one of `after` (with `basis`) or `purge_deleted_after` is always
/// present — `parse_repo_args` rejects an empty `retention()` and rejects
/// `after` without `basis` before this is ever constructed.
pub(crate) struct RetentionSpec {
    /// Age threshold (a `parse_duration`-compatible string, e.g. `"30d"`)
    /// past which a row is stale, measured from `basis`. Soft-deletes the row
    /// on a `soft_delete` repository, hard-deletes otherwise.
    pub(crate) after: Option<String>,
    /// Column read against `after` (e.g. `created_at`). Required when `after`
    /// is set.
    pub(crate) basis: Option<Ident>,
    /// Age threshold past which an already soft-deleted row is hard-purged.
    /// Requires `soft_delete`.
    pub(crate) purge_deleted_after: Option<String>,
    /// Rows deleted per batch. Defaults to
    /// [`DEFAULT_RETENTION_BATCH_SIZE`] when unset.
    pub(crate) batch_size: Option<u64>,
    /// How often the sweep runs. Defaults to
    /// [`DEFAULT_RETENTION_SWEEP_INTERVAL`] when unset.
    pub(crate) every: Option<String>,
}

/// Default rows-per-batch for a `retention(...)` sweep when `batch_size` is
/// not given. Small enough that a single `DELETE`/`UPDATE` never holds a long
/// lock or spikes replication lag; large enough to drain realistic backlogs
/// in a bounded number of round trips.
pub(crate) const DEFAULT_RETENTION_BATCH_SIZE: u64 = 500;

/// Default recurring interval for a `retention(...)` sweep when `every` is
/// not given.
pub(crate) const DEFAULT_RETENTION_SWEEP_INTERVAL: &str = "1h";

/// Upper bound on batches processed in a single sweep run, regardless of
/// `batch_size`. Bounds one run's wall-clock time so a huge backlog drains
/// across multiple scheduled ticks instead of one very long run; the AC's
/// "per-run cap" (issue #1342).
pub(crate) const MAX_RETENTION_BATCHES_PER_RUN: u32 = 1000;
