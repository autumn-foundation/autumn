//! The Postgres [`SearchBackend`] and [`DocumentSource`].
//!
//! Reuses the in-core FTS primitives from #842 — `to_tsvector` / `setweight` /
//! `plainto_tsquery` / `ts_rank_cd` — and adds vectors, with `pgvector` when
//! the extension is available.
//!
//! # Why a framework-owned index table
//!
//! Documents live in **one** table, `autumn_search_documents`, keyed
//! `(index_name, record_id)`, rather than in each model's own `search_vector`
//! column. That buys three things the per-table column cannot:
//!
//! - the index is **engine-agnostic** — swapping to Meilisearch changes the
//!   backend, not every model's migration;
//! - it is **observable and repairable** — you can count, diff, and purge the
//!   index without touching the system of record;
//! - a **backfill** and an incremental reindex write through the exact same
//!   path, so bootstrapping and steady state cannot disagree.
//!
//! The model's own `#[searchable]` column (and `#[repository(searchable)]`'s
//! `search()`) is untouched: this subsumes #842 as one backend, it does not
//! replace it.
//!
//! # Vectors: `pgvector` when present, portable when not
//!
//! `ensure_index` probes for the `vector` extension. When it is installed
//! **and** `search.embedding_dimensions` is configured, embeddings are written
//! to a `vector(N)` column with an ivfflat index and k-NN uses the `<=>`
//! cosine-distance operator. Otherwise they are written to a portable
//! `double precision[]` column and ranked with an `autumn_search_cosine()` SQL
//! function created by the same migration. Same API, same ordering, different
//! speed — so the plugin is deployable on a managed Postgres without
//! `pgvector`, and gets the fast path for free where it exists.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use autumn_web::pagination::Page;
use autumn_web::search::{IndexDefinition, SearchDocument};
use autumn_web::tenancy::TenantId;
use diesel::sql_types::{BigInt, Double, Nullable, Text};
use diesel_async::RunQueryDsl;
use diesel_async::pooled_connection::deadpool::Pool;

use crate::backend::{
    BackendCapabilities, BoxFuture, IndexedDocument, KeywordQuery, SearchBackend, SearchFilter,
    SearchHit, VectorQuery, empty_page,
};
use crate::error::{SearchError, SearchResult};
use crate::source::DocumentSource;
use crate::text::{query_tokens, spaced_words};

type RuntimePool = Pool<autumn_web::RuntimeConnection>;

/// A `sql_query` with its parameters still to be bound.
type BoxedQuery<'a> = diesel::query_builder::BoxedSqlQuery<
    'a,
    autumn_web::RuntimeBackend,
    diesel::query_builder::SqlQuery,
>;

/// Physical table every index's documents live in.
pub const DOCUMENTS_TABLE: &str = "autumn_search_documents";

/// Ledger of deleted records, consulted by a watermarked (backfill) insert.
pub const DELETES_TABLE: &str = "autumn_search_deletes";

/// How long a delete stays in [`DELETES_TABLE`].
///
/// It only has to outlive the longest backfill that could still be holding a
/// stale batch. Seven days is far beyond that and keeps the table small on a
/// delete-heavy index; pruning runs once per process, at `ensure_index`.
const DELETE_RETENTION: &str = "7 days";

/// `ts_rank_cd`'s `{D, C, B, A}` weight array, matching
/// [`weight_factor`](autumn_web::search::weight_factor).
///
/// Postgres' default is `{0.1, 0.2, 0.4, 1.0}`, but the framework's
/// cross-backend ranking contract is `D:1, C:2, B:5, A:10` — `0.5` for `B`,
/// not `0.4`. Leaving it defaulted means a query whose `B` and `C` matches
/// compete ranks differently here than in `MemorySearchBackend`, which the two
/// suites assert is the *same* contract. Kept as a literal (not formatted at
/// call time) so the statement text is stable for the prepared-statement
/// cache; `ts_rank_weights_track_the_framework_factors` fails if
/// `weight_factor` changes without this.
const TS_RANK_WEIGHTS: &str = "'{0.1, 0.2, 0.5, 1.0}'::float4[]";

/// How embeddings are physically stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VectorMode {
    /// `pgvector` is installed and a dimension is configured: a `vector(N)`
    /// column plus an ivfflat index, queried with `<=>`.
    PgVector {
        /// Declared embedding width.
        dimensions: usize,
    },
    /// Portable fallback: `double precision[]` ranked by an
    /// `autumn_search_cosine()` SQL function.
    Array,
}

impl VectorMode {
    /// Whether this mode uses the `pgvector` extension.
    #[must_use]
    pub const fn is_pgvector(self) -> bool {
        matches!(self, Self::PgVector { .. })
    }
}

// ── Rows ────────────────────────────────────────────────────────────────────

#[derive(diesel::QueryableByName)]
struct HitRow {
    #[diesel(sql_type = BigInt)]
    record_id: i64,
    #[diesel(sql_type = Double)]
    score: f64,
}

/// One row of a keyword page: the hit, plus the size of the whole match set.
#[derive(diesel::QueryableByName)]
struct PagedHitRow {
    #[diesel(sql_type = BigInt)]
    record_id: i64,
    #[diesel(sql_type = Double)]
    score: f64,
    #[diesel(sql_type = BigInt)]
    total: i64,
}

#[derive(diesel::QueryableByName)]
struct CountRow {
    #[diesel(sql_type = BigInt)]
    total: i64,
}

#[derive(diesel::QueryableByName)]
struct EmbeddingRow {
    #[diesel(sql_type = Nullable<Text>)]
    embedding: Option<String>,
}

#[derive(diesel::QueryableByName)]
struct SourceRow {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Text)]
    fields: String,
    #[diesel(sql_type = Nullable<Text>)]
    tenant_id: Option<String>,
}

#[derive(diesel::QueryableByName)]
struct WatermarkRow {
    #[diesel(sql_type = Text)]
    watermark: String,
}

#[derive(diesel::QueryableByName)]
struct WidthRow {
    #[diesel(sql_type = BigInt)]
    width: i64,
}

#[derive(diesel::QueryableByName)]
struct ExistsRow {
    #[diesel(sql_type = diesel::sql_types::Bool)]
    present: bool,
}

/// Which optional framework columns a model's table carries.
///
/// `bool_or` over zero rows is NULL, so both fields are nullable — a table
/// that does not exist yet reads as "neither column".
#[derive(diesel::QueryableByName)]
struct OptionalColumnsRow {
    #[diesel(sql_type = Nullable<diesel::sql_types::Bool>)]
    has_tenant: Option<bool>,
    #[diesel(sql_type = Nullable<diesel::sql_types::Bool>)]
    has_deleted_at: Option<bool>,
}

// ── The store ───────────────────────────────────────────────────────────────

/// Postgres-backed search storage.
///
/// Implements **both** [`SearchBackend`] (the index) and [`DocumentSource`]
/// (reading records back out of their own tables), because both need the same
/// connection pool and the same identifier-safety rules. `SearchPlugin::postgres()`
/// installs one instance as both.
///
/// The pool is installed at startup ([`PostgresSearchStore::install_pool`]),
/// so the store can be constructed by the plugin builder before an `AppState`
/// exists.
pub struct PostgresSearchStore {
    pool: OnceLock<RuntimePool>,
    /// Configured embedding width; `None` disables the `pgvector` fast path.
    dimensions: Option<usize>,
    /// Resolved at `ensure_index` time, once per process.
    vector_mode: RwLock<Option<VectorMode>>,
    /// Whether the shared DDL has already run in this process. The statements
    /// are identical for every index, so running them per index is N× the work
    /// and N× the concurrent-boot race window.
    schema_ready: AtomicBool,
    /// Cache of the optional framework columns each source table carries, so a
    /// backfill does not re-probe `pg_attribute` on every batch.
    optional_columns: RwLock<std::collections::HashMap<&'static str, OptionalColumns>>,
    /// Declared width of the PHYSICAL `embedding_vec` column, if it exists —
    /// which is NOT the same question as "is this process in pgvector mode".
    ///
    /// An earlier pgvector-enabled deployment can leave the column behind while
    /// this process falls back to `Array` (dimensions unset, or a width
    /// mismatch). Writes must still keep that column in step, or stale vectors
    /// survive every upsert and a pgvector-mode reader — another replica, or
    /// this one after a config change — silently ranks on obsolete content.
    vector_column_width: RwLock<Option<usize>>,
}

/// Which optional framework columns one source table carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OptionalColumns {
    tenant_id: bool,
    deleted_at: bool,
}

impl std::fmt::Debug for PostgresSearchStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresSearchStore")
            .field("pool_installed", &self.pool.get().is_some())
            .field("dimensions", &self.dimensions)
            .field("vector_mode", &self.vector_mode())
            // UFCS: `RunQueryDsl::load` is in scope and shadows `AtomicBool::load`.
            .field(
                "schema_ready",
                &AtomicBool::load(&self.schema_ready, Ordering::SeqCst),
            )
            .finish_non_exhaustive()
    }
}

impl PostgresSearchStore {
    /// Create a store whose pool is installed later.
    #[must_use]
    pub fn new(dimensions: Option<usize>) -> Self {
        Self {
            pool: OnceLock::new(),
            dimensions,
            vector_mode: RwLock::new(None),
            schema_ready: AtomicBool::new(false),
            optional_columns: RwLock::new(std::collections::HashMap::new()),
            vector_column_width: RwLock::new(None),
        }
    }

    /// Install the application's connection pool. Idempotent; the first call
    /// wins.
    pub fn install_pool(&self, pool: RuntimePool) {
        let _ = self.pool.set(pool);
    }

    /// The resolved vector storage mode, once `ensure_index` has run.
    #[must_use]
    pub fn vector_mode(&self) -> Option<VectorMode> {
        self.vector_mode.read().ok().and_then(|guard| *guard)
    }

    /// Declared width of the physical `embedding_vec` column, if it exists.
    ///
    /// Independent of [`Self::vector_mode`]: the column can outlive the mode
    /// that created it.
    #[must_use]
    pub fn vector_column_width(&self) -> Option<usize> {
        self.vector_column_width
            .read()
            .ok()
            .and_then(|guard| *guard)
    }

    /// Upsert `documents`, optionally refusing to clobber rows written since
    /// `watermark`. The single write path behind both
    /// [`SearchBackend::index`] and [`SearchBackend::index_unless_newer`], so
    /// the conditional and unconditional forms cannot drift apart.
    ///
    /// Issues ONE statement per CHUNK of the batch (almost always exactly
    /// one statement total), not one per document.
    /// [`SearchClient::backfill`](crate::SearchClient::backfill) drives this
    /// with up to `DEFAULT_BACKFILL_BATCH` (500) documents at a time, so a
    /// per-document round trip turned a full-table backfill into one DB
    /// round trip per row — invisible in a buffer ranking (each statement is
    /// cheap) but dominant in `pg_stat_statements.calls`. `index_name` and
    /// `language` are the same for every document in one call, so they are
    /// bound ONCE (`$1`, `$2`) per chunk and referenced by every row, which
    /// is also what keeps a chunk's statement shape — and so its place in
    /// diesel's prepared-statement cache — independent of chunk size.
    ///
    /// `documents` is a caller-supplied slice on a PUBLIC trait method, not
    /// something this type controls the shape of — [`SearchDocument::fields`]
    /// is itself a public, uncapped `Vec` a hand-built document can push
    /// arbitrarily many (even repeated) entries onto — so five defenses
    /// apply before any SQL is built:
    ///
    /// - **duplicate `record_id`s are deduplicated** — a single statement's
    ///   `ON CONFLICT DO UPDATE` cannot affect the same conflict target
    ///   twice (Postgres: "ON CONFLICT DO UPDATE command cannot affect row a
    ///   second time"), so an un-deduplicated multi-row statement would turn
    ///   a batch a hand-built caller (or a third-party `DocumentSource`) is
    ///   entitled to send into a hard error. Which occurrence survives
    ///   depends on `watermark`, because the OLD per-document loop's
    ///   observable behavior differed between the two forms:
    ///     - **unconditional** (`watermark` is `None`): N sequential
    ///       UPSERTs with no guard, so the LAST occurrence's write is what a
    ///       later occurrence would overwrite. Deduplicate keeping the LAST.
    ///     - **watermark-guarded** (`index_unless_newer`): the FIRST
    ///       occurrence's UPSERT sets `updated_at = NOW()`, which is now
    ///       newer than `watermark` — so every LATER occurrence's own guard
    ///       (`WHERE updated_at <= watermark`) fails against that
    ///       just-written row and silently no-ops. Deduplicate keeping the
    ///       FIRST, to match.
    /// - **every document's embedding width is validated BEFORE
    ///   deduplication** — a malformed duplicate that loses the
    ///   keep-first/keep-last coin flip would otherwise be silently
    ///   discarded, masking malformed embedder output the old per-document
    ///   loop always rejected with `DimensionMismatch` (#2311). Only the
    ///   pgvector-mode + physical-`embedding_vec`-column combination
    ///   rejects; other modes keep the row loop's existing behavior
    ///   (a stale column copy is repaired by `NULL`ing it, not by failing
    ///   the batch).
    /// - **the batch is split into chunks sized so no single statement can
    ///   approach Postgres's 65,535 bind-parameter limit**, using each
    ///   document's ACTUAL bind count (not `definition.fields.len()`, which
    ///   undercounts a document built with repeated field entries) —
    ///   however large `BackfillOptions::batch_size`, however many fields
    ///   `definition` declares, or however a hand-built document's own
    ///   `fields` was constructed. Each chunk is still its own atomic
    ///   statement; a batch that needed more than one chunk (never true at
    ///   the framework's own 500-document default with a realistic field
    ///   count) is atomic per CHUNK, not across the whole call — a narrower
    ///   guarantee than the single-chunk case, and disclosed as such rather
    ///   than silently assumed.
    /// - **a chunk also caps at `MAX_ROWS_PER_CHUNK` rows**, independent of
    ///   the parameter budget — a document with few or no weighted fields
    ///   consumes very few binds, so the param budget alone could still
    ///   admit thousands of rows into one statement. The watermark-guarded
    ///   shape joins rows with `UNION ALL`, and a deeply nested chain of
    ///   those risks Postgres' `max_stack_depth` during parsing even while
    ///   comfortably under the bind limit.
    /// - **the deduplicated batch is sorted by `record_id`**, so every
    ///   writer of overlapping ids locks conflict rows in the SAME order.
    ///   The old per-document loop held at most one row lock at a time
    ///   (autocommit per statement); a multi-row statement can hold several
    ///   at once, so two batches indexing the same ids in different orders
    ///   could otherwise lock-and-wait on each other in a cycle — a
    ///   deadlock a per-document loop could never produce. A fixed order
    ///   across every caller makes that cycle impossible, and changes
    ///   nothing about the query's result, since each row's own
    ///   `ON CONFLICT` target is independent of row order.
    #[allow(clippy::too_many_lines)] // one linear per-row statement builder, clearest unsplit
    async fn write_documents(
        &self,
        definition: &IndexDefinition,
        documents: &[IndexedDocument],
        watermark: Option<&str>,
    ) -> SearchResult<()> {
        use std::fmt::Write as _;

        // Leaves comfortable headroom under Postgres' real 65,535
        // bind-parameter cap for the few shared params (`$1`/`$2`[/`$3`]).
        const PARAM_BUDGET: usize = 60_000;

        // A separate cap from `PARAM_BUDGET`: a document with few or no weighted
        // fields consumes very few binds, so the param budget alone could still
        // admit thousands of rows into one statement. The watermarked shape joins
        // rows with `UNION ALL`, and a deeply nested `SELECT ... UNION ALL ...`
        // chain risks Postgres's `max_stack_depth` during parsing and planning — a
        // failure mode neither the old per-document loop nor the unconditional
        // `VALUES` form, a flat list rather than a nested tree, has. Comfortably
        // above the framework's own 500-document default batch, so it never engages
        // for realistic use.
        const MAX_ROWS_PER_CHUNK: usize = 1_000;

        checked(definition)?;
        if documents.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn().await?;
        // Keyed on the PHYSICAL column, not on this process's mode. The
        // column can outlive the mode that created it (dimensions unset, a
        // width mismatch, a mixed fleet), and skipping it then leaves a
        // stale `embedding_vec` behind after every upsert — which a
        // pgvector-mode reader silently ranks on. `None` width means the
        // column is absent and must stay out of the column list entirely.
        let vector_width = self.vector_column_width();
        let (vec_column, vec_update): (&str, String) = if vector_width.is_some() {
            (", embedding_vec", keep_unchanged("embedding_vec"))
        } else {
            ("", String::new())
        };

        // Every supplied document is validated BEFORE `dedupe_by_id`
        // selects the duplicate winner: a malformed duplicate that loses the
        // keep-first/keep-last coin flip would otherwise be silently
        // discarded, masking malformed embedder output that the old
        // per-document loop always rejected (#2311). This runs over the full
        // supplied slice, not the survivors.
        validate_embedding_widths(documents, vector_width, self.vector_mode())?;

        // See the doc comment above for why the direction depends on
        // `watermark`.
        let mut kept_documents = dedupe_by_id(documents, watermark.is_some());

        // Sorted by `record_id` so every writer of overlapping ids — concurrent
        // callers, or successive backfill batches — locks conflict rows in the same
        // order. The old per-document loop held at most one row lock at a time,
        // autocommitting per statement, so it could never deadlock on row-lock
        // order; a multi-row statement can hold several at once, and two batches
        // indexing the same ids in different orders, `[1, 2]` against `[2, 1]`,
        // could lock and wait on each other in a cycle. A fixed ascending order
        // across every caller makes that impossible. Sorting after dedup, not
        // before, because a canonical order only has to hold across the surviving
        // ids, not whichever occurrence of a duplicate lost — and it changes nothing
        // about the query result, since each row's `ON CONFLICT` target is
        // independent of row order.
        kept_documents.sort_unstable_by_key(|document| document.id());

        let mut cursor = 0usize;
        while cursor < kept_documents.len() {
            // $1 index_name, $2 language[, $3 watermark] — shared by every row
            // in this chunk's statement.
            let mut binds = vec![
                Bound::Text(definition.name.to_owned()),
                Bound::Text(definition.language.to_owned()),
            ];
            let watermark_param = watermark.map(|value| {
                binds.push(Bound::Text(value.to_owned()));
                3usize
            });
            let mut next_param: usize = if watermark_param.is_some() { 4 } else { 3 };

            let mut rows = Vec::new();
            let mut record_ids = Vec::new();

            while let Some(&document) = kept_documents.get(cursor) {
                // This document's EXACT bind count: 5 fixed params, +1 for
                // the vector literal if the column exists, +1 per field
                // VALUE the document actually carries that `definition`
                // also declares a weight for — mirrors the loop below
                // exactly (same predicate, `definition.weight_of`), so a
                // document with repeated field entries is measured
                // precisely rather than assumed to carry at most one value
                // per declared field.
                let doc_param_count = 5usize
                    .saturating_add(usize::from(vector_width.is_some()))
                    .saturating_add(
                        document
                            .document
                            .fields
                            .iter()
                            .filter(|field| definition.weight_of(field.name).is_some())
                            .count(),
                    );
                if !rows.is_empty()
                    && (next_param.saturating_add(doc_param_count) > PARAM_BUDGET
                        || rows.len() >= MAX_ROWS_PER_CHUNK)
                {
                    // Would overflow this chunk's param budget or row-count cap:
                    // stop here without consuming `document`, leaving `cursor`
                    // untouched, and let the outer `while` start a fresh chunk for
                    // it. A chunk with zero rows so far always admits at least one
                    // document whatever its size, so a single document pathological
                    // enough to exceed the budget alone gets exactly the old
                    // per-document loop's behaviour: its own statement, which
                    // Postgres would equally have rejected before this change.
                    break;
                }
                cursor = cursor.saturating_add(1);

                let record_id = document.id();
                record_ids.push(record_id);
                let record_id_param = format!("${next_param}");
                binds.push(Bound::BigInt(record_id));
                next_param = next_param.saturating_add(1);

                let tenant_param = format!("${next_param}");
                binds.push(Bound::NullableText(
                    document
                        .document
                        .tenant_id
                        .clone()
                        .map(TenantId::into_string),
                ));
                next_param = next_param.saturating_add(1);

                let fields_param = format!("${next_param}");
                binds.push(Bound::Text(fields_json(document)?));
                next_param = next_param.saturating_add(1);

                let content_param = format!("${next_param}");
                binds.push(Bound::Text(document.document.text()));
                next_param = next_param.saturating_add(1);

                let embedding_param = format!("${next_param}");
                binds.push(Bound::NullableText(
                    document.embedding.as_deref().map(array_literal),
                ));
                next_param = next_param.saturating_add(1);

                let vec_value = if let Some(width) = vector_width {
                    let literal = match document.embedding.as_deref() {
                        // A width the column cannot hold would fail the insert, and
                        // leaving the old value in place is exactly the staleness
                        // this avoids, so it never reaches SQL.
                        //
                        // Whether that is an error depends on which column this
                        // process actually reads. In pgvector mode k-NN runs off
                        // `embedding_vec`, so writing NULL would leave the row
                        // permanently invisible to semantic search while every write
                        // reported success — a silent hole, and the worst outcome
                        // available. Say so instead.
                        //
                        // Returning here leaves this chunk's statement unexecuted, so
                        // a document earlier in the same chunk never reaches SQL
                        // either, unlike the old per-document loop where earlier rows
                        // would already be committed. A prior chunk, if any, has
                        // already committed: see the doc comment above — atomic per
                        // chunk, not across the whole call.
                        Some(embedding) if embedding.len() != width => {
                            if self.vector_mode().is_some_and(VectorMode::is_pgvector) {
                                return Err(SearchError::DimensionMismatch {
                                    expected: width,
                                    actual: embedding.len(),
                                });
                            }
                            // Not in pgvector mode: `embedding_vec` is a
                            // leftover column from a previous width, k-NN runs
                            // off the portable `embedding` array (bound above,
                            // at full width), and NULLing the stale copy is the
                            // correct repair rather than a loss.
                            None
                        }
                        other => other.map(vector_literal),
                    };
                    let placeholder = format!(", ${next_param}::vector");
                    binds.push(Bound::NullableText(literal));
                    next_param = next_param.saturating_add(1);
                    placeholder
                } else {
                    String::new()
                };

                // The weighted tsvector, built exactly as #842 does:
                // `setweight(to_tsvector(<lang>, <value>), <weight>)` per field,
                // concatenated. The weight letter is interpolated, so it comes from
                // the validated definition rather than from the document: a
                // hand-built document, or a third-party `DocumentSource`, can carry
                // any `char`. A field the index does not declare is skipped.
                //
                // The value goes in as `spaced_words`, as the query text does in
                // `keyword_search`: the two must be split the same way to match.
                let mut vector_sql = String::new();
                for field in &document.document.fields {
                    let Some(weight) = definition.weight_of(field.name) else {
                        continue;
                    };
                    if !vector_sql.is_empty() {
                        vector_sql.push_str(" || ");
                    }
                    // `$2::text::regconfig`, not `$2::regconfig`: the same
                    // parameter is also the `language` column value, and the
                    // untyped form is "inconsistent types deduced for
                    // parameter" under any client that does not declare bind
                    // types.
                    let field_value_param = format!("${next_param}");
                    let _ = write!(
                        vector_sql,
                        "setweight(to_tsvector($2::text::regconfig, {field_value_param}), '{weight}')"
                    );
                    binds.push(Bound::Text(spaced_words(&field.value)));
                    next_param = next_param.saturating_add(1);
                }
                if vector_sql.is_empty() {
                    "to_tsvector($2::text::regconfig, '')".clone_into(&mut vector_sql);
                }

                let columns = format!(
                    "$1, {record_id_param}, {tenant_param}, $2, {fields_param}::jsonb, \
                 {content_param}, {vector_sql}, {embedding_param}::double precision[]{vec_value}"
                );
                rows.push(UpsertRow {
                    columns,
                    record_id_param,
                });
            }

            // Only consulted by `upsert_sql` on the unconditional path (the
            // ledger clear), but the slot number and the bind must agree either
            // way, so both are decided here, once, right after the loop that
            // fixed `next_param`.
            let ids_param = next_param;
            if watermark_param.is_none() {
                binds.push(Bound::Ids(record_ids));
            }

            let sql = upsert_sql(&rows, vec_column, &vec_update, ids_param, watermark_param);

            bind_all(
                diesel::sql_query(sql).into_boxed::<autumn_web::RuntimeBackend>(),
                binds,
            )
            .execute(&mut conn)
            .await
            .map_err(SearchError::backend)?;
        }

        Ok(())
    }

    fn pool(&self) -> SearchResult<&RuntimePool> {
        require_postgres_runtime()?;
        self.pool.get().ok_or_else(|| {
            SearchError::Backend(
                "the search store has no database pool; is `database.primary_url` configured?"
                    .to_owned(),
            )
        })
    }

    async fn conn(
        &self,
    ) -> SearchResult<
        diesel_async::pooled_connection::deadpool::Object<autumn_web::RuntimeConnection>,
    > {
        self.pool()?.get().await.map_err(SearchError::backend)
    }
}

/// Narrow a SQL `double precision` score to the `f32` a [`SearchHit`] carries.
///
/// Relevance scores are ranking-only and comparable within a single result
/// set, so `f32` precision is ample; the saturating cast keeps an out-of-range
/// value finite rather than turning it into an infinity that would poison a
/// sort.
#[allow(
    clippy::cast_possible_truncation,
    reason = "scores are ranking-only; f32 precision is deliberate"
)]
const fn narrow_score(score: f64) -> f32 {
    if score.is_finite() { score as f32 } else { 0.0 }
}

/// Validate a definition and return it, so no caller can interpolate an
/// unvalidated identifier into SQL.
fn checked(definition: &IndexDefinition) -> SearchResult<()> {
    definition
        .validate()
        .map_err(|e| SearchError::InvalidIndex(e.to_string()))
}

/// Render an embedding as a Postgres `double precision[]` literal.
///
/// Values are `f32`, so every element is a finite decimal produced by Rust's
/// own float formatting — there is no path for caller text to reach this
/// string. Non-finite values are clamped to `0`, which keeps a malformed
/// embedding from producing invalid SQL.
fn array_literal(vector: &[f32]) -> String {
    let mut out = String::with_capacity(vector.len().saturating_mul(8).saturating_add(2));
    out.push('{');
    for (index, value) in vector.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let value = if value.is_finite() { *value } else { 0.0 };
        out.push_str(&value.to_string());
    }
    out.push('}');
    out
}

/// Render an embedding as a `pgvector` literal (`[1,2,3]`).
fn vector_literal(vector: &[f32]) -> String {
    let mut out = String::with_capacity(vector.len().saturating_mul(8).saturating_add(2));
    out.push('[');
    for (index, value) in vector.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let value = if value.is_finite() { *value } else { 0.0 };
        out.push_str(&value.to_string());
    }
    out.push(']');
    out
}

/// Parse a `double precision[]` / `vector` text representation back to `f32`s.
fn parse_vector(raw: &str) -> Vec<f32> {
    raw.trim_matches(['{', '}', '[', ']'])
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .filter_map(|part| part.trim().parse::<f32>().ok())
        .collect()
}

/// SQL fragment restricting a query to `filter`, plus the parameters it needs.
///
/// Only **literal, developer-controlled** values are interpolated: record ids
/// (`i64`, formatted by Rust) and field names taken from `definition`, which
/// `IndexDefinition::validate` has already checked are bare identifiers. Every
/// caller-supplied *value* is bound, never interpolated.
///
/// An `equals` key that `definition` does not declare renders as `AND FALSE`
/// rather than reaching SQL. A key is an identifier position, so an unchecked
/// one would let request text close the quote and `OR` away every restriction
/// that preceded it — a full widening past the visibility filter, not merely
/// an injection. Failing closed also matches [`SearchFilter::permits`], which
/// returns `false` for a field the document does not carry.
fn filter_sql(
    definition: &IndexDefinition,
    filter: &SearchFilter,
    next_param: &mut usize,
    binds: &mut Vec<Bound>,
) -> String {
    use std::fmt::Write as _;

    let mut sql = String::new();

    if let Some(tenant) = &filter.tenant_id {
        let _ = write!(sql, " AND tenant_id = ${next_param}");
        binds.push(Bound::Text(tenant.clone()));
        *next_param = next_param.saturating_add(1);
    }
    if let Some(allowed) = &filter.allowed_ids {
        if allowed.is_empty() {
            // Unreachable in practice (callers short-circuit on
            // `matches_nothing`), but keep the SQL itself fail-closed.
            sql.push_str(" AND FALSE");
        } else {
            // `= ANY($n)` with a bound array, not an interpolated `IN (…)`
            // list: the literal form would mint a distinct prepared statement
            // for every distinct id set.
            let _ = write!(sql, " AND record_id = ANY(${next_param})");
            binds.push(Bound::Ids(allowed.clone()));
            *next_param = next_param.saturating_add(1);
        }
    }
    if !filter.excluded_ids.is_empty() {
        let _ = write!(sql, " AND NOT (record_id = ANY(${next_param}))");
        binds.push(Bound::Ids(filter.excluded_ids.clone()));
        *next_param = next_param.saturating_add(1);
    }
    for (field, value) in &filter.equals {
        if field == crate::backend::TENANT_FILTER_KEY {
            let _ = write!(sql, " AND tenant_id = ${next_param}");
        } else if definition.has_field(field) {
            // Allowlisted against the definition, whose field names
            // `IndexDefinition::validate` has already checked are bare
            // identifiers; the *value* is bound.
            let _ = write!(sql, " AND fields ->> '{field}' = ${next_param}");
        } else {
            // Not a declared field: match nothing, bind nothing, and do NOT
            // advance the parameter counter.
            sql.push_str(" AND FALSE");
            continue;
        }
        binds.push(Bound::Text(value.clone()));
        *next_param = next_param.saturating_add(1);
    }
    sql
}

/// The ` AND <score> >= $n` fragment for a minimum-score bound, advancing
/// `next_param` when one is emitted.
///
/// The threshold is **bound, never interpolated**. `min_score` can come
/// straight off a request, and diesel's prepared-statement cache is keyed on
/// SQL text and never evicts — so a formatted value mints a permanent
/// statement per distinct threshold, and a caller sweeping values grows the
/// cache without bound until the server dies. That is the same failure the
/// LIMIT/OFFSET binds exist to prevent, and the same one that made
/// interpolated ids an OOM on every backfill.
///
/// Emitted only when a bound was asked for, because it repeats the
/// (non-trivial) score expression. A non-finite bound is dropped rather than
/// bound: "no threshold" is the safe reading of "not a number", and `>= NaN`
/// would silently match nothing.
fn score_threshold_sql(score_expr: &str, min_score: Option<f32>, next_param: &mut usize) -> String {
    if !min_score.is_some_and(f32::is_finite) {
        return String::new();
    }
    let sql = format!(" AND {score_expr} >= ${next_param}::double precision");
    *next_param = next_param.saturating_add(1);
    sql
}

/// The pgvector k-NN statement, with `predicate` (from [`filter_sql`]) in the
/// scan and `$1` index name, `$2` query vector, then the threshold and limit
/// parameters taken from `next_param`.
///
/// Each row's distance is computed **once**. `embedding_vec` is stored out of
/// line (TOAST) at any realistic width (768 dims is 3 KB), so every evaluation
/// of `<=>` fetches the vector again through the TOAST index; naming the
/// distance in the `WHERE`, the select list and the `ORDER BY` separately
/// tripled that read.
///
/// **Filtered** queries must not be served by the ivfflat index. ivfflat picks
/// its candidate lists by distance before the `WHERE` clause runs, so a
/// selective tenant or visibility predicate can leave the probed lists holding
/// few or none of the rows the caller may see, returning short or empty while
/// qualifying neighbours sit in unprobed lists. That is a wrong answer to an
/// authorization-scoped query, not merely an approximate one. Ordering the
/// output of an `OFFSET 0` subquery is opaque to the planner, so the scan is
/// exact; the subquery also computes the score once, and the outer `WHERE`
/// drops NaN scores before `LIMIT`.
///
/// NaN comes from a zero-norm stored vector (an empty embed text), for which
/// pgvector's `<=>` returns NaN. Postgres sorts NaN above every number, so
/// under `DESC` those rows would take the first `LIMIT` slots and the
/// Rust-side `is_finite` filter, which runs after `LIMIT`, could not give them
/// back (#2313). Postgres also treats NaN as equal to itself, so `x <> 'NaN'`
/// is the test that excludes it; a self-equality test keeps it.
///
/// **Unfiltered** queries keep the form ivfflat can serve: the inner query
/// orders by the distance it selects. NaN sorts after every real distance
/// under `ASC`, so a zero-norm row only fills a slot no real neighbour wanted,
/// and the Rust-side filter drops it.
fn pgvector_knn_sql(
    filtered: bool,
    predicate: &str,
    min_score: Option<f32>,
    next_param: &mut usize,
) -> String {
    const DISTANCE: &str = "(embedding_vec <=> $2::vector)";
    const SCORE: &str = "(1 - (embedding_vec <=> $2::vector))::double precision";
    if filtered {
        let threshold = score_threshold_sql("score", min_score, next_param);
        let limit_param = *next_param;
        format!(
            "SELECT record_id, score FROM (SELECT record_id, {SCORE} AS score \
             FROM {DOCUMENTS_TABLE} WHERE index_name = $1 AND embedding_vec IS NOT NULL{predicate} \
             OFFSET 0) AS scored WHERE score <> 'NaN'::double precision{threshold} \
             ORDER BY score DESC, record_id ASC LIMIT ${limit_param}"
        )
    } else {
        let threshold = score_threshold_sql(SCORE, min_score, next_param);
        let limit_param = *next_param;
        format!(
            "SELECT record_id, (1 - distance)::double precision AS score FROM \
             (SELECT record_id, {DISTANCE} AS distance FROM {DOCUMENTS_TABLE} \
             WHERE index_name = $1 AND embedding_vec IS NOT NULL{predicate}{threshold} \
             ORDER BY {DISTANCE} ASC, record_id ASC LIMIT ${limit_param}) AS nearest \
             ORDER BY distance ASC, record_id ASC"
        )
    }
}

/// The array-mode k-NN statement, with `predicate` (from [`filter_sql`]) in the
/// scan and `$1` index name, `$2` query vector, then the width, threshold and
/// limit parameters taken from `next_param`. The caller binds the width (the
/// query vector's length) right after the predicate's values.
///
/// `unnest(a, b)` pads the shorter array with NULLs and silently mis-scores,
/// so a stored embedding of another width is excluded rather than ranked;
/// pgvector's `<=>` errors instead, a documented divergence. `array_length`
/// returns `integer`, hence the cast on the bound width.
///
/// Each row's embedding is **read once**. A 768-wide `double precision[]` is
/// about 4 KB even after compression, so it is stored in the TOAST table, and
/// every function that takes the column fetches it again through the TOAST
/// index. Naming `embedding` in both the width check and the score doubled
/// that read. The `OFFSET 0` subquery selects `embedding[:]`, a whole-array
/// slice, which is a new in-memory array; the width check, the threshold and
/// the score all take that copy. `OFFSET 0` keeps the planner from merging
/// the subquery into the outer query.
fn array_knn_sql(predicate: &str, min_score: Option<f32>, next_param: &mut usize) -> String {
    const SCORE: &str = "autumn_search_cosine(e, $2::double precision[])";
    let width_param = *next_param;
    *next_param = next_param.saturating_add(1);
    let threshold = score_threshold_sql(SCORE, min_score, next_param);
    let limit_param = *next_param;
    format!(
        "SELECT record_id, {SCORE} AS score FROM (\
         SELECT record_id, embedding[:] AS e FROM {DOCUMENTS_TABLE} \
         WHERE index_name = $1 AND embedding IS NOT NULL{predicate} OFFSET 0\
         ) d WHERE array_length(e, 1) = ${width_param}::integer{threshold} \
         ORDER BY {SCORE} DESC, record_id ASC LIMIT ${limit_param}"
    )
}

/// References into `documents` keeping only ONE occurrence of each
/// `record_id` — the FIRST if `keep_first`, else the LAST — in ascending
/// original-index order.
///
/// `documents` is a caller-supplied slice on a PUBLIC trait method
/// (`SearchBackend::index` / `index_unless_newer`), so nothing guarantees
/// unique ids — a hand-built batch, or a third-party `DocumentSource`, is
/// entitled to send the same record twice. A single multi-row statement
/// cannot tolerate that the way the old per-document loop did (N sequential
/// UPSERTs), because Postgres rejects `ON CONFLICT DO UPDATE` acting on the
/// same conflict target twice within one statement — see
/// [`PostgresSearchStore::write_documents`]'s doc comment for why the
/// surviving occurrence has to differ between the watermarked and
/// unconditional forms to match the old loop's observable result.
fn dedupe_by_id(documents: &[IndexedDocument], keep_first: bool) -> Vec<&IndexedDocument> {
    let mut index_for_id: std::collections::HashMap<i64, usize> =
        std::collections::HashMap::with_capacity(documents.len());
    for (index, document) in documents.iter().enumerate() {
        if keep_first {
            index_for_id.entry(document.id()).or_insert(index);
        } else {
            index_for_id.insert(document.id(), index);
        }
    }
    let mut kept_indices: Vec<usize> = index_for_id.into_values().collect();
    kept_indices.sort_unstable();
    kept_indices
        .into_iter()
        .filter_map(|index| documents.get(index))
        .collect()
}

/// Reject a batch carrying a wrong-width embedding BEFORE [`dedupe_by_id`]
/// selects the duplicate winner.
///
/// The old per-document loop validated every document as it wrote it, so a
/// malformed embedder output always surfaced as
/// [`SearchError::DimensionMismatch`]. Deduplication runs first now, and a
/// malformed duplicate that loses the keep-first/keep-last coin flip is
/// silently discarded — an unconditional batch `[bad-width id=1, valid id=1]`
/// succeeds, and a watermark-guarded batch `[valid id=1, bad-width id=1]`
/// succeeds too. Malformed output from the app's embedder is then masked
/// rather than reported (#2311).
///
/// This mirrors the per-document check the row loop in `write_documents`
/// still applies: only the pgvector-mode + physical-`embedding_vec`-column
/// combination rejects a width mismatch. Every other combination keeps the
/// loop's existing behavior — notably the portable/`Array` mode, where a
/// stale `embedding_vec` copy left by a previous width is repaired by `NULL`ing
/// it rather than failing the batch.
fn validate_embedding_widths(
    documents: &[IndexedDocument],
    vector_width: Option<usize>,
    vector_mode: Option<VectorMode>,
) -> SearchResult<()> {
    let Some(width) = vector_width else {
        // No physical column: nothing to validate against.
        return Ok(());
    };
    if !vector_mode.is_some_and(VectorMode::is_pgvector) {
        // Only pgvector-mode writers run k-NN off `embedding_vec`; other
        // modes write the portable `embedding` array at full width and let
        // the row loop repair a stale column copy by NULLing it.
        return Ok(());
    }
    for document in documents {
        if let Some(embedding) = document.embedding.as_deref()
            && embedding.len() != width
        {
            return Err(SearchError::DimensionMismatch {
                expected: width,
                actual: embedding.len(),
            });
        }
    }
    Ok(())
}

/// The `record_id` order `delete()` binds for its ledger `INSERT ...
/// unnest($2)`.
///
/// The insert acquires its tombstone rows in array order, so the array must
/// be ascending to match the unconditional batch's `ORDER BY record_id FOR
/// UPDATE` tombstone clear — opposite orders on the two paths deadlock over
/// the same tombstones (#2310). Kept as a pure helper so the ordering
/// contract is unit-testable without a database.
fn ascending_ids(ids: &[i64]) -> Vec<i64> {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable();
    sorted
}

/// One row's already-rendered column-value expression list, in the exact
/// order `upsert_sql`'s INSERT column list declares (`index_name,
/// record_id, tenant_id, language, fields, content, search_vector,
/// embedding[, embedding_vec]`) — built by [`PostgresSearchStore::write_documents`],
/// one per document in the batch.
///
/// `record_id_param` is carried alongside `columns` rather than parsed back
/// out of it, because the watermark guard (below) needs this row's OWN
/// `record_id` placeholder to restrict the tombstone check to this record,
/// and every row's placeholder number differs.
struct UpsertRow {
    columns: String,
    record_id_param: String,
}

/// The `DO UPDATE` assignment for a large document column: `, col = <new>`,
/// where `<new>` is the stored value when it equals the incoming one.
///
/// A reindex rewrites every column, and most reindexes change nothing a
/// search reads: a repository update to a column outside the index, or a
/// backfill run over an index that is already current. These columns are
/// usually stored out of line in TOAST. A fresh value from `EXCLUDED` is
/// stored there again, so the new row version writes new chunks, and
/// Postgres sees a new
/// `search_vector` datum, so the update is never HOT and the GIN index takes
/// every lexeme of the document again. The stored datum carries its old TOAST
/// pointer, so keeping it writes no TOAST and lets the update be HOT.
///
/// The row still gets a new version and `updated_at = NOW()`, which the
/// backfill watermark relies on. Only how an equal value is stored changes.
/// Equality is the column type's `=`: for the `DOUBLE PRECISION[]` and
/// `vector` embeddings that treats `-0.0` and `0.0` as equal, which no
/// distance or score can tell apart.
fn keep_unchanged(column: &str) -> String {
    format!(
        ", {column} = CASE WHEN {DOCUMENTS_TABLE}.{column} IS DISTINCT FROM EXCLUDED.{column} \
         THEN EXCLUDED.{column} ELSE {DOCUMENTS_TABLE}.{column} END"
    )
}

/// The document upsert for a whole batch of rows in ONE statement, optionally
/// guarded by a watermark in parameter slot `watermark_param`. `ids_param`
/// names the slot bound to the array of every row's `record_id`, consulted
/// only on the unconditional (ledger-clearing) path below.
///
/// One statement rather than one per document: `write_documents` used to
/// issue this per document, which turned a 500-document backfill batch into
/// 500 round trips — invisible in a buffer-cost ranking (each statement is
/// cheap) but dominant in `pg_stat_statements.calls`. Batching costs nothing
/// in complexity here because every row's SQL is still built exactly as
/// before (same per-field `setweight`/`to_tsvector` expression, same casts);
/// this function only decides how the per-row fragments are joined into one
/// statement.
///
/// The guard goes on **both** arms, and the two failures are different:
///
/// - the `DO UPDATE` arm covers a record a concurrent reindex REWROTE — a
///   stale backfill batch would otherwise put the old text back;
/// - the insert arm covers one it DELETED. With the row gone there is no
///   conflict, so an unguarded insert re-creates the record and resurrects
///   something a user deleted. `autumn_search_deletes` exists precisely
///   because, once the document is gone, it is the only evidence the insert
///   path has that anything happened.
///
/// `INSERT ... SELECT ... UNION ALL SELECT ...` rather than a multi-row
/// `VALUES` when guarding, because `VALUES` admits no predicate and the
/// delete guard would have nowhere to attach. `ON CONFLICT` applies to the
/// unioned `SELECT` form just the same, and each arm can carry its own
/// `record_id` while all still sharing parameter slot `watermark_param` for
/// the watermark itself — bound once, not once per row.
fn upsert_sql(
    rows: &[UpsertRow],
    vec_column: &str,
    vec_update: &str,
    ids_param: usize,
    watermark_param: Option<usize>,
) -> String {
    let (guard, values_source) = watermark_param.map_or_else(
        || {
            (
                String::new(),
                format!(
                    "VALUES {}",
                    rows.iter()
                        .map(|row| format!("({})", row.columns))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )
        },
        |slot| {
            (
                format!(" WHERE {DOCUMENTS_TABLE}.updated_at <= ${slot}::timestamptz"),
                rows.iter()
                    .map(|row| {
                        format!(
                            "SELECT {} \
                             WHERE NOT EXISTS (SELECT 1 FROM {DELETES_TABLE} d \
                               WHERE d.index_name = $1 AND d.record_id = {} \
                                 AND d.deleted_at > ${slot}::timestamptz)",
                            row.columns, row.record_id_param
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" UNION ALL "),
            )
        },
    );
    let upsert = format!(
        "INSERT INTO {DOCUMENTS_TABLE} \
           (index_name, record_id, tenant_id, language, fields, content, \
            search_vector, embedding{vec_column}) \
         {values_source} \
         ON CONFLICT (index_name, record_id) DO UPDATE SET \
           tenant_id = EXCLUDED.tenant_id, \
           language = EXCLUDED.language{fields}{content}{search_vector}{embedding}{vec_update}, \
           updated_at = NOW(){guard}",
        fields = keep_unchanged("fields"),
        content = keep_unchanged("content"),
        search_vector = keep_unchanged("search_vector"),
        embedding = keep_unchanged("embedding"),
    );

    if watermark_param.is_some() {
        // A watermarked (backfill) write leaves the ledger alone: its batch is
        // older than any tombstone by construction, so it has nothing to say
        // about whether the delete still stands.
        return upsert;
    }

    // An unconditional write is the record coming back — a reindex read the row and found
    // it present, which supersedes any earlier delete — so the tombstone is cleared, or a
    // later backfill would skip a record that exists.
    //
    // In the same statement, for the reason the round before learned the hard way. As two
    // statements a delete can interleave: the upsert commits, the delete commits (document
    // removed, tombstone written), and then the trailing clear erases that newer tombstone
    // while the document stays absent, leaving a backfill able to see neither and resurrect
    // the record. One statement means the two possible serializations are "upsert+clear,
    // then delete" (document absent, tombstone present) and "delete, then upsert+clear"
    // (document present, no tombstone). Both are consistent; the inconsistent interleaving
    // cannot happen.
    //
    // `cleared` locks the ledger rows in ascending `record_id` order — via `ORDER BY`
    // plus `FOR UPDATE` in a `SELECT`, the only thing that actually controls Postgres's
    // row-lock acquisition order — matching `delete()`'s `INSERT ... unnest($2)` order.
    // A bare `DELETE ... WHERE record_id = ANY($n)` locks whatever rows its scan visits,
    // independent of the array's order, so racing an oppositely-ordered `delete()` over
    // the same tombstones could deadlock: each statement holds one ledger row and waits
    // for the other (#2310).
    format!(
        "WITH upserted AS ( \
           {upsert} \
         ), \
         cleared AS ( \
           SELECT record_id FROM {DELETES_TABLE} \
           WHERE index_name = $1 AND record_id = ANY(${ids_param}) \
           ORDER BY record_id \
           FOR UPDATE \
         ) \
         DELETE FROM {DELETES_TABLE} \
         WHERE index_name = $1 AND record_id IN (SELECT record_id FROM cleared)"
    )
}

/// The bound value for [`score_threshold_sql`], if it emitted a fragment.
///
/// Kept next to it so the two cannot disagree about whether a parameter was
/// consumed — a mismatch would shift every later parameter by one.
fn score_threshold_bind(min_score: Option<f32>) -> Option<Bound> {
    min_score
        .filter(|min| min.is_finite())
        .map(|min| Bound::Double(f64::from(min)))
}

/// One bound parameter.
///
/// Exists so a query can be assembled as `(sql, Vec<Bound>)` and bound in one
/// place, rather than every call site tracking two parallel lists of differing
/// SQL types.
#[derive(Debug, Clone, PartialEq)]
enum Bound {
    Text(String),
    NullableText(Option<String>),
    BigInt(i64),
    Double(f64),
    Ids(Vec<i64>),
}

/// Bind `binds`, in order, onto a boxed query.
fn bind_all(mut query: BoxedQuery<'_>, binds: impl IntoIterator<Item = Bound>) -> BoxedQuery<'_> {
    for bound in binds {
        query = match bound {
            Bound::Text(value) => query.bind::<Text, _>(value),
            Bound::NullableText(value) => query.bind::<Nullable<Text>, _>(value),
            Bound::BigInt(value) => query.bind::<BigInt, _>(value),
            Bound::Double(value) => query.bind::<Double, _>(value),
            Bound::Ids(values) => bind_ids(query, values),
        };
    }
    query
}

/// Refuse every use of this store on a `SQLite` build of autumn-web.
///
/// The store sends Postgres SQL. An app can build it and install a `SQLite`
/// pool without the plugin, so every trait method checks first, before any
/// early return, and the pool accessor checks too (#2539 §5).
#[allow(
    clippy::unnecessary_wraps,
    clippy::missing_const_for_fn,
    reason = "the SQLite arm of `backend_select!` returns an error"
)]
fn require_postgres_runtime() -> SearchResult<()> {
    autumn_web::backend_select! {
        pg => { Ok(()) },
        sqlite => {
            Err(SearchError::Backend(
                "PostgresSearchStore needs the Postgres backend, but this build of autumn-web \
                 uses SQLite (`--features sqlite`)"
                    .to_owned(),
            ))
        },
    }
}

/// Bind an id list as a Postgres `BIGINT[]`.
///
/// `SQLite` has no array type. The store refuses every query on a `SQLite`
/// build ([`require_postgres_runtime`]), so that arm does not run. It binds
/// the ids as JSON text to keep the bind count correct and the crate free of
/// panics.
fn bind_ids(query: BoxedQuery<'_>, values: Vec<i64>) -> BoxedQuery<'_> {
    autumn_web::backend_select! {
        pg => { query.bind::<diesel::sql_types::Array<BigInt>, _>(values) },
        sqlite => { query.bind::<Text, _>(serde_json::Value::from(values).to_string()) },
    }
}

impl SearchBackend for PostgresSearchStore {
    fn name(&self) -> &'static str {
        "postgres"
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
            .with_vector(true)
            .with_weighted_fields(true)
            .with_embedding_readback(true)
            .with_conditional_index(true)
    }

    fn write_watermark(&self) -> BoxFuture<'_, SearchResult<Option<String>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            // The DATABASE's clock, not the process's. `updated_at` is set by
            // `NOW()` server-side, so comparing it against an app-side
            // timestamp would be at the mercy of clock skew between however
            // many app instances and the database — and the whole point of the
            // watermark is deciding which of two writes is newer.
            let mut conn = self.conn().await?;
            let row = diesel::sql_query("SELECT NOW()::text AS watermark")
                .get_result::<WatermarkRow>(&mut conn)
                .await
                .map_err(SearchError::backend)?;
            Ok(Some(row.watermark))
        })
    }

    fn index_unless_newer<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        documents: &'a [IndexedDocument],
        watermark: Option<&'a str>,
    ) -> BoxFuture<'a, SearchResult<()>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            self.write_documents(definition, documents, watermark).await
        })
    }

    fn ensure_index<'a>(
        &'a self,
        definition: &'a IndexDefinition,
    ) -> BoxFuture<'a, SearchResult<()>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            let mut conn = self.conn().await?;

            // The DDL is the same for every index, so run it once per process
            // rather than once per registered model.
            if !self.schema_ready.swap(true, Ordering::SeqCst)
                && let Err(error) = Self::apply_schema(&mut conn).await
            {
                // Let a later index retry the DDL rather than leaving the
                // process permanently believing the schema exists.
                self.schema_ready.store(false, Ordering::SeqCst);
                return Err(error);
            }

            // Resolve the vector storage mode once per process. A managed
            // Postgres without `pgvector` must still work, so a failed
            // `CREATE EXTENSION` degrades rather than aborting boot.
            if self.vector_mode().is_none() {
                let mode = match self.dimensions {
                    // Threaded `&mut conn` rather than acquiring a second
                    // connection: holding two at boot deadlocks a pool of one.
                    Some(dimensions) if self.try_enable_pgvector(&mut conn, dimensions).await? => {
                        VectorMode::PgVector { dimensions }
                    }
                    _ => VectorMode::Array,
                };
                if let Ok(mut guard) = self.vector_mode.write() {
                    *guard = Some(mode);
                }

                // Probe the PHYSICAL column regardless of the resolved mode: it
                // may have been created by an earlier deployment, and writes
                // have to keep it in step either way.
                let width = Self::vector_column_width_of(&mut conn).await?;
                if let Ok(mut guard) = self.vector_column_width.write() {
                    *guard = width;
                }
                tracing::info!(
                    ?mode,
                    vector_column_width = ?width,
                    "autumn-search postgres vector storage resolved"
                );

                // Prune the delete ledger once per process. An entry only has
                // to outlive the longest backfill that could still hold a
                // stale batch; past that it is dead weight on a delete-heavy
                // index. Best-effort — a failure here must not abort boot.
                if let Err(error) = diesel::sql_query(format!(
                    "DELETE FROM {DELETES_TABLE} WHERE deleted_at < NOW() - INTERVAL '{DELETE_RETENTION}'"
                ))
                .execute(&mut conn)
                .await
                {
                    tracing::warn!(%error, "autumn-search could not prune the delete ledger");
                }
            }
            Ok(())
        })
    }

    fn index<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        documents: &'a [IndexedDocument],
    ) -> BoxFuture<'a, SearchResult<()>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            self.write_documents(definition, documents, None).await
        })
    }

    fn delete<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        ids: &'a [i64],
    ) -> BoxFuture<'a, SearchResult<()>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            // `IN ()` is a syntax error, so an empty slice must never reach SQL.
            if ids.is_empty() {
                return Ok(());
            }
            let mut conn = self.conn().await?;
            // One statement, via a data-modifying CTE.
            //
            // Removing the document and recording the delete are two halves of one
            // fact, and a concurrent backfill must never observe the gap between
            // them: after the DELETE commits but before the ledger row exists, a
            // watermarked insert sees no document to conflict with and no delete to
            // be blocked by, so it re-creates the record — and writing the tombstone
            // afterwards does not take it back out. Two autocommitted statements have
            // exactly that window.
            //
            // A CTE rather than an explicit transaction, because a single statement is
            // atomic under autocommit with nothing to roll back, and it keeps this off
            // diesel-async's transaction API. Postgres runs a data-modifying CTE to
            // completion whether or not the outer query reads it, so the DELETE needs
            // no RETURNING. `deleted_at` is refreshed on a replayed delete, so a retry
            // cannot age out earlier than the delete it repeats.
            //
            // `doomed` locks its rows in ascending `record_id` order — matching
            // `write_documents`' and `clear`'s order — via `ORDER BY` plus `FOR
            // UPDATE` in a `SELECT`, the only thing that actually controls Postgres's
            // row-lock acquisition order. Binding a pre-sorted array to `record_id =
            // ANY($2)` does not: Postgres may satisfy that predicate with a
            // sequential, bitmap, or index scan and locks rows in whatever order the
            // scan visits them, independent of the array's order, so a bare `DELETE
            // ... WHERE record_id = ANY($2)` could lock out of order and deadlock
            // against a concurrent `write_documents` batch.
            //
            // The ledger half needs the same treatment in reverse: the `INSERT ...
            // unnest($2)` below acquires its tombstone rows in array order, so the
            // array is pre-sorted ascending to match the unconditional batch's
            // `ORDER BY record_id FOR UPDATE` tombstone clear. Opposite orders on
            // the two paths deadlock over the same tombstones (#2310).
            let sorted_ids = ascending_ids(ids);
            bind_all(
                diesel::sql_query(format!(
                    "WITH doomed AS ( \
                       SELECT record_id FROM {DOCUMENTS_TABLE} \
                       WHERE index_name = $1 AND record_id = ANY($2) \
                       ORDER BY record_id \
                       FOR UPDATE \
                     ), \
                     removed AS ( \
                       DELETE FROM {DOCUMENTS_TABLE} \
                       WHERE index_name = $1 AND record_id IN (SELECT record_id FROM doomed) \
                     ) \
                     INSERT INTO {DELETES_TABLE} (index_name, record_id) \
                     SELECT $1, unnest($2::bigint[]) \
                     ON CONFLICT (index_name, record_id) DO UPDATE SET deleted_at = NOW()"
                ))
                .into_boxed::<autumn_web::RuntimeBackend>(),
                [
                    Bound::Text(definition.name.to_owned()),
                    Bound::Ids(sorted_ids),
                ],
            )
            .execute(&mut conn)
            .await
            .map_err(SearchError::backend)?;
            Ok(())
        })
    }

    fn clear<'a>(&'a self, definition: &'a IndexDefinition) -> BoxFuture<'a, SearchResult<()>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            let mut conn = self.conn().await?;
            // Documents and ledger in one statement, for the same reason `delete` uses
            // a CTE: a purge is a deliberate reset, and a concurrent write must not be
            // able to observe half of it. The ledger has to go too, or the rebuild that
            // follows would silently skip everything previously deleted.
            //
            // `doomed` locks its rows in ascending `record_id` order — `FOR UPDATE` on
            // a sorted `SELECT` acquires locks in the order rows are produced —
            // matching `write_documents`' and `delete`'s ascending order. A bare
            // `DELETE ... WHERE index_name = $1` would instead lock whatever rows its
            // scan visits, physical heap order for a sequential scan, which a
            // concurrent `write_documents` batch touching the same rows in ascending
            // order could deadlock against.
            diesel::sql_query(format!(
                "WITH doomed AS ( \
                   SELECT record_id FROM {DOCUMENTS_TABLE} \
                   WHERE index_name = $1 \
                   ORDER BY record_id \
                   FOR UPDATE \
                 ), \
                 removed AS ( \
                   DELETE FROM {DOCUMENTS_TABLE} \
                   WHERE index_name = $1 AND record_id IN (SELECT record_id FROM doomed) \
                 ) \
                 DELETE FROM {DELETES_TABLE} WHERE index_name = $1"
            ))
            .bind::<Text, _>(definition.name.to_owned())
            .execute(&mut conn)
            .await
            .map_err(SearchError::backend)?;
            Ok(())
        })
    }

    fn keyword_search<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        query: &'a KeywordQuery,
    ) -> BoxFuture<'a, SearchResult<Page<SearchHit>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            // Fail closed: a blank query and an impossible filter both return
            // an empty page having issued NO query — never a full scan.
            if query_tokens(&query.text).is_none() || query.filter.matches_nothing() {
                return Ok(empty_page(&query.page));
            }

            let mut conn = self.conn().await?;
            // $1 index_name, $2 language, $3 query text.
            let mut param = 4_usize;
            let mut binds: Vec<Bound> = Vec::new();
            let predicate = filter_sql(definition, &query.filter, &mut param, &mut binds);
            let head = [
                Bound::Text(definition.name.to_owned()),
                Bound::Text(definition.language.to_owned()),
                Bound::Text(spaced_words(&query.text)),
            ];

            // `plainto_tsquery` (not `websearch_to_tsquery`): the documented
            // cross-backend contract is "every token must match, operators are
            // not syntax". It is parameterized, so a hostile query string can
            // neither inject nor widen the result set.
            let where_clause = format!(
                "index_name = $1 \
                 AND search_vector @@ plainto_tsquery($2::text::regconfig, $3){predicate}"
            );

            // LIMIT/OFFSET are BOUND: interpolating them would mint a distinct
            // prepared statement per page, which the unbounded statement cache
            // never evicts.
            let limit_param = param;
            let offset_param = param.saturating_add(1);
            let size = i64::from(query.page.size());
            let offset = i64::from(query.page.page().saturating_sub(1)).saturating_mul(size);
            // The page and the total come from one scan: `COUNT(*) OVER ()`
            // runs over the whole match set before ORDER BY/LIMIT/OFFSET cut
            // it to the page, so each row carries the total. A separate
            // COUNT statement re-ran the same bitmap heap scan (and, for a
            // term common enough that the planner filters on the heap,
            // detoasted every matching search_vector again). One statement
            // also reads the page and its total from one snapshot.
            //
            // `OFFSET 0` keeps the subquery from being pulled up, so the
            // window buffers only (record_id, score), not the search_vector,
            // and the outer sort stays a top-N heapsort.
            let rows = bind_all(
                diesel::sql_query(format!(
                    "SELECT record_id, score, COUNT(*) OVER ()::bigint AS total \
                     FROM (SELECT record_id, \
                                  ts_rank_cd({TS_RANK_WEIGHTS}, search_vector, \
                                             plainto_tsquery($2::text::regconfig, $3))::double precision \
                                    AS score \
                           FROM {DOCUMENTS_TABLE} WHERE {where_clause} OFFSET 0) AS hits \
                     ORDER BY score DESC, record_id ASC \
                     LIMIT ${limit_param} OFFSET ${offset_param}"
                ))
                .into_boxed::<autumn_web::RuntimeBackend>(),
                head.iter()
                    .cloned()
                    .chain(binds.iter().cloned())
                    .chain([Bound::BigInt(size), Bound::BigInt(offset)]),
            )
            .load::<PagedHitRow>(&mut conn)
            .await
            .map_err(SearchError::backend)?;

            let total = match rows.first() {
                Some(row) => row.total,
                // An empty first page means nothing matched.
                None if offset == 0 => 0,
                // A page past the end carries no row to read the total from.
                None => bind_all(
                    diesel::sql_query(format!(
                        "SELECT COUNT(*)::bigint AS total FROM {DOCUMENTS_TABLE} WHERE {where_clause}"
                    ))
                    .into_boxed::<autumn_web::RuntimeBackend>(),
                    head.into_iter().chain(binds),
                )
                .get_result::<CountRow>(&mut conn)
                .await
                .map_err(SearchError::backend)?
                .total,
            };

            Ok(Page::new(
                rows.into_iter()
                    .map(|row| {
                        SearchHit::new(definition.name, row.record_id, narrow_score(row.score))
                    })
                    .collect(),
                total,
                &query.page,
            ))
        })
    }

    fn vector_search<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        query: &'a VectorQuery,
    ) -> BoxFuture<'a, SearchResult<Vec<SearchHit>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            if !definition.supports_vector_search() {
                return Err(SearchError::VectorUnsupported {
                    index: definition.name.to_owned(),
                });
            }
            if query.filter.matches_nothing() || query.limit == 0 || query.vector.is_empty() {
                return Ok(Vec::new());
            }

            let mut conn = self.conn().await?;
            // $1 index_name, $2 the query vector (bound as text, cast in SQL).
            let mut param = 3_usize;
            let mut binds: Vec<Bound> = Vec::new();
            let predicate = filter_sql(definition, &query.filter, &mut param, &mut binds);

            let pgvector = self.vector_mode().is_some_and(VectorMode::is_pgvector);
            // A filter here is an AUTHORIZATION boundary as often as not — a
            // tenant, a visibility allowlist, a `similar_to` self-exclusion.
            let filtered = query.filter != SearchFilter::default();
            // Both modes score cosine similarity, so the two orderings agree —
            // pgvector's `<=>` is cosine distance, hence `1 - d`.
            let (query_vector, sql) = if pgvector {
                (
                    vector_literal(&query.vector),
                    pgvector_knn_sql(filtered, &predicate, query.min_score, &mut param),
                )
            } else {
                // The width is bound, not interpolated. It is the length of a
                // caller-supplied vector, so formatting it mints a permanent
                // prepared statement per distinct length in a cache that never
                // evicts — the same unbounded growth the ids, limits, offsets, and
                // score threshold are all bound to avoid.
                let sql = array_knn_sql(&predicate, query.min_score, &mut param);
                binds.push(Bound::BigInt(
                    i64::try_from(query.vector.len()).unwrap_or(i64::MAX),
                ));
                (array_literal(&query.vector), sql)
            };

            let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
            let rows = bind_all(
                diesel::sql_query(sql).into_boxed::<autumn_web::RuntimeBackend>(),
                [
                    Bound::Text(definition.name.to_owned()),
                    Bound::Text(query_vector),
                ]
                .into_iter()
                .chain(binds)
                // The threshold parameter, when one was emitted, sits between
                // the filter binds and the limit — matching the order `param`
                // handed the numbers out above.
                .chain(score_threshold_bind(query.min_score))
                .chain([Bound::BigInt(limit)]),
            )
            .load::<HitRow>(&mut conn)
            .await
            .map_err(SearchError::backend)?;

            Ok(rows
                .into_iter()
                // A zero-norm vector makes pgvector's `<=>` return NaN, which
                // sorts FIRST under `DESC`. The `WHERE` predicate excludes
                // those rows before `LIMIT` (#2313); this filter stays as
                // defense-in-depth so a NaN score can never surface.
                .filter(|row| row.score.is_finite())
                .map(|row| SearchHit::new(definition.name, row.record_id, narrow_score(row.score)))
                .collect())
        })
    }

    fn embedding<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        id: i64,
        filter: &'a SearchFilter,
    ) -> BoxFuture<'a, SearchResult<Option<Vec<f32>>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            // A record the filter excludes reads back as absent — this is a
            // query like any other, and the seed id is caller-supplied.
            if filter.matches_nothing() {
                return Ok(None);
            }
            let mut conn = self.conn().await?;
            // $1 index_name, $2 record_id.
            let mut param = 3_usize;
            let mut binds: Vec<Bound> = Vec::new();
            let predicate = filter_sql(definition, filter, &mut param, &mut binds);

            let rows = bind_all(
                diesel::sql_query(format!(
                    "SELECT embedding::text AS embedding FROM {DOCUMENTS_TABLE} \
                     WHERE index_name = $1 AND record_id = $2{predicate}"
                ))
                .into_boxed::<autumn_web::RuntimeBackend>(),
                [Bound::Text(definition.name.to_owned()), Bound::BigInt(id)]
                    .into_iter()
                    .chain(binds),
            )
            .load::<EmbeddingRow>(&mut conn)
            .await
            .map_err(SearchError::backend)?;

            Ok(rows
                .into_iter()
                .next()
                .and_then(|row| row.embedding)
                .map(|raw| parse_vector(&raw)))
        })
    }
}

impl PostgresSearchStore {
    /// Apply the shared DDL under an advisory lock.
    ///
    /// `CREATE TABLE/INDEX IF NOT EXISTS` and `CREATE OR REPLACE FUNCTION` are
    /// **not** race-free: concurrent boots hit `duplicate key value violates
    /// unique constraint "pg_type_typname_nsp_index"` and `tuple concurrently
    /// updated`. Without this, a rolling deploy would intermittently abort a
    /// replica's boot. A session-level advisory lock serializes them; it is
    /// released explicitly below and, if the process dies, when the connection
    /// closes.
    async fn apply_schema(
        conn: &mut diesel_async::pooled_connection::deadpool::Object<autumn_web::RuntimeConnection>,
    ) -> SearchResult<()> {
        const LOCK: &str = "hashtext('autumn_search_schema')::bigint";

        diesel::sql_query(format!("SELECT pg_advisory_lock({LOCK})"))
            .execute(&mut *conn)
            .await
            .map_err(SearchError::backend)?;

        let mut outcome = Ok(());
        for statement in SCHEMA_STATEMENTS {
            if let Err(error) = diesel::sql_query(*statement).execute(&mut *conn).await {
                outcome = Err(SearchError::backend(error));
                break;
            }
        }

        // Released on every path, including the error one. Each DDL statement
        // is its own transaction under autocommit, so a failure above does not
        // leave the session unable to run this.
        let _ = diesel::sql_query(format!("SELECT pg_advisory_unlock({LOCK})"))
            .execute(&mut *conn)
            .await;

        outcome
    }

    /// Declared width of the physical `embedding_vec` column, or `None` when
    /// the column does not exist.
    ///
    /// `atttypmod` carries a `vector`'s declared dimension count. Resolved via
    /// `to_regclass` so it follows the same `search_path` the queries do.
    async fn vector_column_width_of(
        conn: &mut diesel_async::pooled_connection::deadpool::Object<autumn_web::RuntimeConnection>,
    ) -> SearchResult<Option<usize>> {
        let rows = diesel::sql_query(format!(
            "SELECT COALESCE(atttypmod, 0)::bigint AS width FROM pg_attribute \
             WHERE attrelid = to_regclass('{DOCUMENTS_TABLE}') \
               AND attname = 'embedding_vec' AND NOT attisdropped"
        ))
        .get_results::<WidthRow>(conn)
        .await
        .map_err(SearchError::backend)?;

        Ok(rows
            .into_iter()
            .next()
            .and_then(|row| usize::try_from(row.width).ok()))
    }

    /// Try to install `pgvector` and add the accelerated column + index.
    ///
    /// Returns `false` (rather than erroring) when the extension is not
    /// available: the portable array path is a complete implementation, so a
    /// managed Postgres without `pgvector` must boot, not crash.
    ///
    /// Takes the caller's connection: acquiring a second one while the caller
    /// holds the first deadlocks a pool of size 1 at boot.
    async fn try_enable_pgvector(
        &self,
        conn: &mut diesel_async::pooled_connection::deadpool::Object<autumn_web::RuntimeConnection>,
        dimensions: usize,
    ) -> SearchResult<bool> {
        if diesel::sql_query("CREATE EXTENSION IF NOT EXISTS vector")
            .execute(&mut *conn)
            .await
            .is_err()
        {
            tracing::info!(
                "pgvector is not available; autumn-search will store embeddings as \
                 double precision[] and rank with autumn_search_cosine()"
            );
            return Ok(false);
        }

        let present = diesel::sql_query(
            "SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector') AS present",
        )
        .get_result::<ExistsRow>(&mut *conn)
        .await
        .map_err(SearchError::backend)?
        .present;
        if !present {
            return Ok(false);
        }

        // `dimensions` is a `usize` from config, formatted by Rust — no caller
        // text reaches this statement.
        diesel::sql_query(format!(
            "ALTER TABLE {DOCUMENTS_TABLE} \
             ADD COLUMN IF NOT EXISTS embedding_vec vector({dimensions})"
        ))
        .execute(&mut *conn)
        .await
        .map_err(SearchError::backend)?;

        // `ADD COLUMN IF NOT EXISTS` is a silent no-op against an existing
        // column of a DIFFERENT width, which would leave the store believing
        // it is in `PgVector{new}` while every insert fails with "expected
        // <old> dimensions". Verify what is actually there.
        let existing_width = Self::vector_column_width_of(conn)
            .await?
            .and_then(|w| i64::try_from(w).ok());
        if let Some(width) = existing_width
            && width > 0
            && usize::try_from(width).unwrap_or(0) != dimensions
        {
            tracing::warn!(
                configured = dimensions,
                existing = width,
                "autumn-search: the pgvector column has a different width than \
                 `search.embedding_dimensions`; falling back to the portable \
                 double precision[] path. Drop `autumn_search_documents.embedding_vec` \
                 and re-run a full backfill to adopt the new width."
            );
            return Ok(false);
        }

        // Adopt embeddings written while the store was in Array mode —
        // otherwise every pre-existing document silently vanishes from k-NN
        // (the query filters `embedding_vec IS NOT NULL`) until a full
        // backfill happens to run. Rows written *after* this point stay in step
        // via `index()`, which keys on the physical column rather than on the
        // mode. The array casts straight to `vector`; its text form is `{…}`,
        // which pgvector's input function rejects.
        diesel::sql_query(format!(
            "UPDATE {DOCUMENTS_TABLE} SET embedding_vec = embedding::vector \
             WHERE embedding IS NOT NULL AND embedding_vec IS NULL \
               AND array_length(embedding, 1) = {dimensions}"
        ))
        .execute(&mut *conn)
        .await
        .map_err(SearchError::backend)?;

        // Best-effort: an ivfflat index needs training data and fails on an
        // empty table in some versions. Its absence costs speed, not
        // correctness, so never fail boot for it.
        let _ = diesel::sql_query(format!(
            "CREATE INDEX IF NOT EXISTS autumn_search_documents_embedding_vec_idx \
             ON {DOCUMENTS_TABLE} USING ivfflat (embedding_vec vector_cosine_ops) \
             WITH (lists = 100)"
        ))
        .execute(&mut *conn)
        .await;

        Ok(true)
    }
}

impl DocumentSource for PostgresSearchStore {
    fn fetch<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        ids: &'a [i64],
    ) -> BoxFuture<'a, SearchResult<Vec<SearchDocument>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            self.load_documents(definition, Selection::Ids(ids)).await
        })
    }

    fn scan<'a>(
        &'a self,
        definition: &'a IndexDefinition,
        after: Option<i64>,
        limit: usize,
    ) -> BoxFuture<'a, SearchResult<Vec<SearchDocument>>> {
        Box::pin(async move {
            require_postgres_runtime()?;
            checked(definition)?;
            self.load_documents(definition, Selection::After { after, limit })
                .await
        })
    }
}

/// Which source rows to project.
enum Selection<'a> {
    /// Exactly these ids (a reindex).
    Ids(&'a [i64]),
    /// The next `limit` rows after `after`, by ascending id (a backfill).
    After { after: Option<i64>, limit: usize },
}

impl PostgresSearchStore {
    /// The optional framework columns `definition`'s source table carries,
    /// cached per index.
    ///
    /// Resolved through `to_regclass`, which follows the connection's
    /// `search_path` exactly as the projection below does. An
    /// `information_schema` probe filtered on `current_schema()` would answer
    /// about a different table whenever the model lives in a non-first schema
    /// — silently blanking `tenant_id` and re-indexing soft-deleted rows.
    async fn optional_columns(
        &self,
        definition: &IndexDefinition,
        conn: &mut diesel_async::pooled_connection::deadpool::Object<autumn_web::RuntimeConnection>,
    ) -> SearchResult<OptionalColumns> {
        if let Ok(cache) = self.optional_columns.read()
            && let Some(columns) = cache.get(definition.name)
        {
            return Ok(*columns);
        }

        let row = diesel::sql_query(
            "SELECT bool_or(attname = 'tenant_id')  AS has_tenant, \
                    bool_or(attname = 'deleted_at') AS has_deleted_at \
             FROM pg_attribute \
             WHERE attrelid = to_regclass($1) AND attnum > 0 AND NOT attisdropped",
        )
        .bind::<Text, _>(definition.name.to_owned())
        .get_result::<OptionalColumnsRow>(conn)
        .await
        .map_err(SearchError::backend)?;

        let columns = OptionalColumns {
            tenant_id: row.has_tenant.unwrap_or(false),
            deleted_at: row.has_deleted_at.unwrap_or(false),
        };
        if let Ok(mut cache) = self.optional_columns.write() {
            cache.insert(definition.name, columns);
        }
        Ok(columns)
    }

    /// Project a model's table into `(id, fields json, tenant_id)`.
    ///
    /// Fully generic: the column list comes from the validated
    /// [`IndexDefinition`], so no per-model code is generated anywhere. The
    /// values are returned as one JSON object rather than N columns, which is
    /// what lets a single `QueryableByName` struct serve every model.
    ///
    /// The key column comes from [`IndexDefinition::key_column`], which
    /// `#[model]` fills in from the `#[id]` field — so a model keyed on
    /// `article_id` backfills as readily as one keyed on `id`. `validate()`
    /// has already checked it is a bare identifier; it is quoted here anyway,
    /// so a column named after a reserved word still works.
    async fn load_documents(
        &self,
        definition: &IndexDefinition,
        selection: Selection<'_>,
    ) -> SearchResult<Vec<SearchDocument>> {
        // ONE connection for both statements: acquiring a second while holding
        // the first deadlocks a small pool.
        let mut conn = self.conn().await?;
        let columns = self.optional_columns(definition, &mut conn).await?;
        let key = format!("\"{}\"", definition.key_column);

        let mut binds: Vec<Bound> = Vec::new();
        let mut param = 1_usize;
        let mut predicates: Vec<String> = Vec::new();
        let mut limit_clause = String::new();

        match selection {
            Selection::Ids(ids) => {
                predicates.push(format!("{key} = ANY(${param})"));
                binds.push(Bound::Ids(ids.to_vec()));
            }
            Selection::After { after, limit } => {
                if let Some(after) = after {
                    predicates.push(format!("{key} > ${param}"));
                    binds.push(Bound::BigInt(after));
                    param = param.saturating_add(1);
                }
                limit_clause = format!(" LIMIT ${param}");
                binds.push(Bound::BigInt(i64::try_from(limit).unwrap_or(i64::MAX)));
            }
        }
        // Both conditions: the column has to exist, and the model's repository has to
        // actually be `soft_delete`.
        //
        // Column presence alone is not the question. A `deleted_at` that is audit
        // history — a supported shape, whose finders return those rows — would
        // otherwise be read as a tombstone here: reindex would see the row as absent
        // and delete its document, and a purging backfill would drop it entirely. The
        // index would hide records the app still shows.
        //
        // When the repository is `soft_delete`, the filter is required for the
        // mirror-image reason: `after_delete_commit` removes the document, and a later
        // backfill would put it straight back — searchable while `find` hides it.
        if columns.deleted_at && definition.soft_delete {
            predicates.push("deleted_at IS NULL".to_owned());
        }
        let where_clause = if predicates.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", predicates.join(" AND "))
        };

        let tenant = if columns.tenant_id {
            "tenant_id::text"
        } else {
            "NULL::text"
        };

        // `::bigint`: the row is decoded as `BigInt`, so an `integer`/`serial`
        // key column would be a runtime deserialization error the compiler
        // cannot see. Aliased to `id` because that is what `SourceRow` names.
        let rows = bind_all(
            diesel::sql_query(format!(
                "SELECT {key}::bigint AS id, {} AS fields, {tenant} AS tenant_id \
                 FROM \"{}\" {where_clause} ORDER BY {key} ASC{limit_clause}",
                fields_projection(definition),
                definition.name,
            ))
            .into_boxed::<autumn_web::RuntimeBackend>(),
            binds,
        )
        .load::<SourceRow>(&mut conn)
        .await
        .map_err(SearchError::backend)?;

        let mut documents = Vec::with_capacity(rows.len());
        for row in rows {
            let values: std::collections::BTreeMap<String, String> =
                serde_json::from_str(&row.fields).map_err(SearchError::backend)?;
            let mut document = SearchDocument::new(definition.name, row.id);
            for field in definition.fields.iter() {
                let value = values.get(field.name).cloned().unwrap_or_default();
                document = document.with_field(field.name, field.weight, value);
            }
            if let Some(embed) = definition.embed_field
                && let Some(text) = values.get(embed)
                && !text.is_empty()
            {
                document.embed_text = Some(text.clone());
            }
            document.tenant_id = row.tenant_id.map(TenantId::from);
            documents.push(document);
        }
        Ok(documents)
    }
}

/// The `jsonb_build_object(...)` projection for `definition`'s fields.
///
/// Chunked and concatenated with `||`: `jsonb_build_object` is variadic-"any"
/// and Postgres caps a function call at **100 arguments**, so a model with
/// more than 50 searchable fields would otherwise be a hard
/// `cannot pass more than 100 arguments to a function` error.
fn fields_projection(definition: &IndexDefinition) -> String {
    /// 40 pairs = 80 arguments, comfortably under the cap.
    const PAIRS_PER_CHUNK: usize = 40;

    let pairs: Vec<String> = definition
        .fields
        .iter()
        .map(|field| format!("'{0}', COALESCE(\"{0}\"::text, '')", field.name))
        .collect();
    if pairs.is_empty() {
        return "'{}'::jsonb::text".to_owned();
    }
    let merged = pairs
        .chunks(PAIRS_PER_CHUNK)
        .map(|chunk| format!("jsonb_build_object({})", chunk.join(", ")))
        .collect::<Vec<_>>()
        .join(" || ");
    // Parenthesized before the cast: `::` binds TIGHTER than `||`, so
    // `a || b::text` casts only the final chunk and then asks Postgres for
    // `jsonb || text` — which is not a jsonb merge. The result is either an
    // operator error or two objects concatenated into invalid JSON that
    // `load_documents` then fails to deserialize. Only reachable past the
    // chunk boundary, which is exactly the case the chunking exists to serve.
    format!("({merged})::text")
}

/// The `fields` JSON one document is stored with.
fn fields_json(document: &IndexedDocument) -> SearchResult<String> {
    serde_json::to_string(
        &document
            .document
            .fields
            .iter()
            .map(|f| (f.name, f.value.clone()))
            .collect::<std::collections::BTreeMap<_, _>>(),
    )
    .map_err(SearchError::backend)
}

/// DDL for the framework-owned index, applied idempotently on every boot.
///
/// Not a `diesel_migrations` set: the table is plugin-owned infrastructure,
/// not application schema, and every statement is `IF NOT EXISTS`, so running
/// it on each boot is both safe and self-repairing.
const SCHEMA_STATEMENTS: &[&str] = &[
    // Durable evidence that a record was deleted, and WHEN.
    //
    // A hard delete leaves no trace, so a backfill batch scanned before the
    // delete would insert the record straight back — the `ON CONFLICT` guard
    // cannot help, because with the row gone there is no conflict to guard.
    // The ledger is what a conditional insert consults instead. Rows are
    // pruned once they are older than any backfill could plausibly be.
    "CREATE TABLE IF NOT EXISTS autumn_search_deletes (
        index_name TEXT        NOT NULL,
        record_id  BIGINT      NOT NULL,
        deleted_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        PRIMARY KEY (index_name, record_id)
    )",
    "CREATE INDEX IF NOT EXISTS autumn_search_deletes_pruning_idx
        ON autumn_search_deletes (deleted_at)",
    "CREATE TABLE IF NOT EXISTS autumn_search_documents (
        index_name    TEXT        NOT NULL,
        record_id     BIGINT      NOT NULL,
        tenant_id     TEXT,
        language      TEXT        NOT NULL DEFAULT 'simple',
        fields        JSONB       NOT NULL DEFAULT '{}'::jsonb,
        content       TEXT        NOT NULL DEFAULT '',
        search_vector TSVECTOR    NOT NULL DEFAULT to_tsvector('simple', ''),
        embedding     DOUBLE PRECISION[],
        updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        PRIMARY KEY (index_name, record_id)
    )",
    "CREATE INDEX IF NOT EXISTS autumn_search_documents_vector_idx
        ON autumn_search_documents USING GIN (search_vector)",
    "CREATE INDEX IF NOT EXISTS autumn_search_documents_tenant_idx
        ON autumn_search_documents (index_name, tenant_id)",
    // Portable cosine similarity for the non-pgvector path. `unnest(a, b)`
    // walks both arrays in lockstep; a zero-norm vector yields 0 rather than a
    // division by zero.
    "CREATE OR REPLACE FUNCTION autumn_search_cosine(a DOUBLE PRECISION[], b DOUBLE PRECISION[])
     RETURNS DOUBLE PRECISION LANGUAGE sql IMMUTABLE AS $$
        SELECT COALESCE(
            SUM(t.x * t.y) / NULLIF(SQRT(SUM(t.x * t.x)) * SQRT(SUM(t.y * t.y)), 0),
            0
        )
        FROM unnest(a, b) AS t(x, y)
     $$",
];

#[cfg(test)]
mod tests {
    use autumn_web::search::SearchIndexField;

    use super::*;

    const FIELDS: &[SearchIndexField] = &[
        SearchIndexField::new("title", 'A'),
        SearchIndexField::new("body", 'B'),
    ];

    // An app can use the store without the plugin. On a SQLite build, every
    // query is refused before it reaches the pool (#2539 §5).
    #[test]
    fn the_store_needs_the_postgres_backend() {
        let result = require_postgres_runtime();
        autumn_web::backend_select! {
            pg => {
                assert!(result.is_ok(), "{result:?}");
            },
            sqlite => {
                let message = result.expect_err("refused on SQLite").to_string();
                assert!(message.contains("SQLite"), "{message}");
            },
        }
    }

    fn definition() -> IndexDefinition {
        IndexDefinition::new("articles", "english", FIELDS, Some("body"), false)
    }

    // A short-circuit (an empty id list here) must not hide the backend
    // mismatch on SQLite (#2539 review).
    #[tokio::test]
    async fn an_early_return_does_not_skip_the_backend_check() {
        let store = PostgresSearchStore::new(None);
        let result = store.delete(&definition(), &[]).await;
        autumn_web::backend_select! {
            pg => {
                assert!(result.is_ok(), "{result:?}");
            },
            sqlite => {
                let message = result.expect_err("refused on SQLite").to_string();
                assert!(message.contains("SQLite"), "{message}");
            },
        }
    }

    fn doc(id: i64) -> IndexedDocument {
        IndexedDocument::new(autumn_web::search::SearchDocument::new("articles", id))
    }

    #[test]
    fn unconditional_dedup_keeps_the_last_occurrence() {
        // The unconditional (`index`) form ran N sequential UPSERTs with no
        // guard, so a later occurrence's write is what actually persists —
        // keep the LAST, to match.
        let documents = vec![doc(1), doc(2), doc(1), doc(3), doc(2)];
        let kept: Vec<i64> = dedupe_by_id(&documents, false)
            .into_iter()
            .map(IndexedDocument::id)
            .collect();
        // documents[2] (id=1) and documents[4] (id=2) are the LAST
        // occurrences of their ids; documents[3] (id=3) is unique.
        // Ascending original-index order: 1, 3, 2.
        assert_eq!(kept, vec![1, 3, 2], "{kept:?}");
    }

    #[test]
    fn watermark_guarded_dedup_keeps_the_first_occurrence() {
        // The old per-document loop's FIRST occurrence sets
        // `updated_at = NOW()`, which is newer than `watermark` — so every
        // LATER occurrence's own `WHERE updated_at <= watermark` guard fails
        // against that just-written row and silently no-ops. Keep the
        // FIRST, to match.
        let documents = vec![doc(1), doc(2), doc(1), doc(3), doc(2)];
        let kept: Vec<i64> = dedupe_by_id(&documents, true)
            .into_iter()
            .map(IndexedDocument::id)
            .collect();
        // documents[0] (id=1) and documents[1] (id=2) are the FIRST
        // occurrences of their ids; documents[3] (id=3) is unique.
        // Ascending original-index order: 1, 2, 3.
        assert_eq!(kept, vec![1, 2, 3], "{kept:?}");
    }

    #[test]
    fn no_duplicates_keeps_every_index_in_order_either_direction() {
        let documents = vec![doc(10), doc(20), doc(30)];
        for keep_first in [true, false] {
            let kept: Vec<i64> = dedupe_by_id(&documents, keep_first)
                .into_iter()
                .map(IndexedDocument::id)
                .collect();
            assert_eq!(kept, vec![10, 20, 30], "keep_first={keep_first}");
        }
    }

    #[test]
    fn deduplicated_documents_sort_by_record_id_regardless_of_input_order() {
        // The mechanism write_documents relies on to prevent a cross-batch
        // deadlock: two callers indexing the same ids in different orders
        // (e.g. `[1, 2]` and `[2, 1]`) must both end up locking conflict
        // rows in the SAME order, or they can lock-and-wait on each other.
        // A canonical (ascending) order across every caller is what makes
        // that impossible — verified here for both dedup directions and
        // several input orderings.
        for keep_first in [true, false] {
            for documents in [
                vec![doc(2), doc(1), doc(3)],
                vec![doc(3), doc(1), doc(2)],
                vec![doc(1), doc(3), doc(2)],
            ] {
                let mut kept: Vec<&IndexedDocument> = dedupe_by_id(&documents, keep_first);
                kept.sort_unstable_by_key(|document| document.id());
                let ids: Vec<i64> = kept.into_iter().map(IndexedDocument::id).collect();
                assert_eq!(
                    ids,
                    vec![1, 2, 3],
                    "keep_first={keep_first} input={documents:?}"
                );
            }
        }
    }

    fn doc_with_embedding(id: i64, width: usize) -> IndexedDocument {
        doc(id).with_embedding(vec![0.0; width])
    }

    const PGVECTOR_MODE: Option<VectorMode> = Some(VectorMode::PgVector { dimensions: 4 });

    fn assert_dimension_mismatch(error: &SearchError, expected: usize, actual: usize) {
        assert!(
            matches!(
                error,
                SearchError::DimensionMismatch {
                    expected: exp,
                    actual: act
                } if *exp == expected && *act == actual
            ),
            "{error:?}"
        );
    }

    #[test]
    fn embedding_widths_are_validated_before_unconditional_dedup_can_hide_a_bad_duplicate() {
        // #2311: the issue's exact scenario. Unconditional (`index`) dedup
        // keeps the LAST occurrence, so the malformed first entry never
        // reaches the row loop's width check — without pre-dedup validation
        // this batch succeeds and the malformed embedder output is masked.
        let documents = vec![
            doc_with_embedding(1, 3), // bad width, loses the coin flip
            doc_with_embedding(1, 4), // valid, survives dedup
        ];
        let error = validate_embedding_widths(&documents, Some(4), PGVECTOR_MODE)
            .expect_err("a wrong-width embedding must be rejected");
        assert_dimension_mismatch(&error, 4, 3);
    }

    #[test]
    fn embedding_widths_are_validated_before_guarded_dedup_can_hide_a_bad_duplicate() {
        // Watermark-guarded (`index_unless_newer`) dedup keeps the FIRST
        // occurrence, so a malformed LATER duplicate is the one that would
        // be silently discarded.
        let documents = vec![
            doc_with_embedding(1, 4), // valid, survives dedup
            doc_with_embedding(1, 3), // bad width, loses the coin flip
        ];
        let error = validate_embedding_widths(&documents, Some(4), PGVECTOR_MODE)
            .expect_err("a wrong-width embedding must be rejected");
        assert_dimension_mismatch(&error, 4, 3);
    }

    #[test]
    fn embedding_width_validation_accepts_a_clean_batch() {
        let documents = vec![
            doc_with_embedding(1, 4),
            doc_with_embedding(2, 4),
            doc(3), // no embedding at all is fine
        ];
        validate_embedding_widths(&documents, Some(4), PGVECTOR_MODE)
            .expect("a clean batch must validate");
    }

    #[test]
    fn embedding_width_validation_only_rejects_in_pgvector_mode() {
        // The portable/`Array` mode does not reject a width mismatch: the
        // row loop repairs a stale `embedding_vec` copy from a previous
        // width by NULLing it, so pre-dedup validation must not change that
        // behavior.
        let documents = vec![doc_with_embedding(1, 3)];
        validate_embedding_widths(&documents, Some(4), Some(VectorMode::Array))
            .expect("non-pgvector mode must not reject a width mismatch");
    }

    #[test]
    fn embedding_width_validation_skips_when_there_is_no_physical_column() {
        // `None` width means the `embedding_vec` column is absent and must
        // stay out of the write entirely — nothing to validate against.
        let documents = vec![doc_with_embedding(1, 3)];
        validate_embedding_widths(&documents, None, PGVECTOR_MODE)
            .expect("no physical column means no validation");
    }

    #[test]
    fn greedy_chunking_never_lets_a_statement_approach_the_bind_limit_even_with_repeated_fields() {
        // Mirrors write_documents' own greedy accounting: `SearchDocument::fields`
        // is a public, uncapped `Vec` — a hand-built document can carry the
        // SAME declared field many times over, each contributing its own
        // bind. A per-document estimate based on `definition.fields.len()`
        // (one declared field, one possible value) would undercount this;
        // the real code counts each document's ACTUAL matching-field
        // entries instead. Reproduces the reported case: many documents
        // each carrying far more copies of one field than the index
        // declares.
        const PARAM_BUDGET: usize = 60_000;
        let weight_of = |name: &str| if name == "title" { Some('A') } else { None };

        // 800 documents, each with the SAME declared field repeated 90
        // times: 5 fixed + 90 = 95 binds/document, 800 * 95 = 76,000 total —
        // over PARAM_BUDGET, so this MUST split into more than one chunk.
        let mut documents = Vec::new();
        for id in 0..800i64 {
            let mut document = autumn_web::search::SearchDocument::new("articles", id);
            for _ in 0..90 {
                document = document.with_field("title", 'A', "x");
            }
            documents.push(IndexedDocument::new(document));
        }

        let mut chunks: Vec<usize> = Vec::new();
        let mut next_param = 3usize; // $1 index_name, $2 language (no watermark)
        let mut chunk_len = 0usize;
        for document in &documents {
            let doc_param_count = 5usize.saturating_add(
                document
                    .document
                    .fields
                    .iter()
                    .filter(|field| weight_of(field.name).is_some())
                    .count(),
            );
            if chunk_len > 0 && next_param.saturating_add(doc_param_count) > PARAM_BUDGET {
                chunks.push(next_param);
                next_param = 3;
                chunk_len = 0;
            }
            next_param = next_param.saturating_add(doc_param_count);
            chunk_len = chunk_len.saturating_add(1);
        }
        chunks.push(next_param);

        assert!(
            chunks.len() > 1,
            "the fixture must force more than one chunk: {chunks:?}"
        );
        for &total in &chunks {
            assert!(
                total < 65_535,
                "a chunk's total bind count {total} must stay under Postgres' bind limit: \
                 {chunks:?}"
            );
        }
    }

    #[test]
    fn a_row_count_cap_bounds_chunk_size_even_when_the_param_budget_never_would() {
        // A document with NO weighted fields binds only 5 params — the
        // param budget alone would admit 60_000 / 5 = 12,000 rows into one
        // chunk. The watermark-guarded shape joins rows with `UNION ALL`,
        // and a chain that deep risks Postgres' `max_stack_depth` during
        // parsing even while comfortably under the bind limit — so a
        // SEPARATE row-count cap has to apply regardless of how cheap each
        // row's params are.
        const PARAM_BUDGET: usize = 60_000;
        const MAX_ROWS_PER_CHUNK: usize = 1_000;
        let doc_param_count = 5usize; // no weighted fields on any document

        let mut chunks: Vec<usize> = Vec::new();
        let mut next_param = 3usize;
        let mut chunk_len = 0usize;
        for _ in 0..5_000 {
            if chunk_len > 0
                && (next_param.saturating_add(doc_param_count) > PARAM_BUDGET
                    || chunk_len >= MAX_ROWS_PER_CHUNK)
            {
                chunks.push(chunk_len);
                next_param = 3;
                chunk_len = 0;
            }
            next_param = next_param.saturating_add(doc_param_count);
            chunk_len = chunk_len.saturating_add(1);
        }
        chunks.push(chunk_len);

        assert!(
            chunks.len() > 1,
            "5,000 minimal-field documents must still split into more than one chunk: {chunks:?}"
        );
        for &len in &chunks {
            assert!(
                len <= MAX_ROWS_PER_CHUNK,
                "a chunk of {len} rows must never exceed MAX_ROWS_PER_CHUNK: {chunks:?}"
            );
        }
    }

    #[test]
    fn a_filtered_vector_query_does_not_let_ivfflat_decide_what_is_visible() {
        // Unfiltered: the inner query orders by the DISTANCE it selects, the
        // form ivfflat can serve.
        let mut param = 3;
        let open = pgvector_knn_sql(false, "", None, &mut param);
        assert!(
            open.contains("ORDER BY (embedding_vec <=> $2::vector) ASC, record_id ASC LIMIT $3)"),
            "{open}"
        );

        // Filtered: the outer query orders the output of an `OFFSET 0`
        // subquery, which the planner cannot serve from ivfflat, so the scan
        // is exact. ivfflat probes lists before the WHERE clause runs, so a
        // selective authorization filter could otherwise return short or empty
        // while authorized neighbours sit in unprobed lists.
        let mut param = 4;
        let scoped = pgvector_knn_sql(true, " AND tenant_id = $3", None, &mut param);
        assert!(
            scoped.contains("AND tenant_id = $3 OFFSET 0) AS scored")
                && scoped.ends_with("ORDER BY score DESC, record_id ASC LIMIT $4"),
            "a filtered query must not be served by the approximate index: {scoped}"
        );
    }

    #[test]
    fn a_pgvector_query_names_each_rows_distance_once() {
        // `embedding_vec` is TOASTed at realistic widths, and every
        // evaluation of `<=>` fetches it again. The filtered form computes it
        // in the subquery's select list only; the unfiltered form names it in
        // the select list and an `ORDER BY` the planner matches to it.
        for filtered in [false, true] {
            let mut param = 3;
            let sql = pgvector_knn_sql(filtered, "", None, &mut param);
            let scan_where = sql
                .split(" WHERE ")
                .nth(1)
                .and_then(|rest| rest.split(" ORDER BY ").next())
                .unwrap_or_default();
            assert!(
                !scan_where.contains("<=>"),
                "the scan's WHERE must not evaluate the distance: {sql}"
            );
        }
    }

    #[test]
    fn an_array_mode_query_names_the_stored_embedding_once() {
        // Every function that takes the TOASTed `embedding` column fetches it
        // again. Only the subquery's `embedding[:]` may name it; the width
        // check, the threshold and the score read the in-memory copy `e`.
        for min_score in [None, Some(0.5)] {
            let mut param = 4;
            let sql = array_knn_sql(" AND tenant_id = $3", min_score, &mut param);
            assert_eq!(sql.matches("embedding[:]").count(), 1, "{sql}");
            assert_eq!(
                sql.replace("embedding[:]", "")
                    .matches("embedding,")
                    .count(),
                0,
                "no function may take the stored column: {sql}"
            );
            assert!(
                sql.contains(
                    "AND tenant_id = $3 OFFSET 0) d WHERE array_length(e, 1) = $4::integer"
                ),
                "{sql}"
            );
        }
    }

    #[test]
    fn the_array_mode_query_numbers_width_threshold_then_limit() {
        let mut param = 3;
        let open = array_knn_sql("", None, &mut param);
        assert_eq!(param, 4, "the width takes one slot");
        assert!(
            open.contains("array_length(e, 1) = $3::integer ORDER BY"),
            "{open}"
        );
        assert!(open.ends_with("LIMIT $4"), "{open}");

        let mut param = 3;
        let min = array_knn_sql("", Some(0.25), &mut param);
        assert_eq!(param, 5, "width, then threshold, then limit");
        assert!(
            min.contains("array_length(e, 1) = $3::integer AND autumn_search_cosine(e, $2::double precision[]) >= $4::double precision"),
            "{min}"
        );
        assert!(min.ends_with("LIMIT $5"), "{min}");
    }

    #[test]
    fn the_pgvector_filtered_query_excludes_nan_scores_before_limit() {
        // Zero-norm stored vectors make pgvector's `<=>` return NaN, which
        // Postgres sorts above every number, so under `DESC` they would take
        // `LIMIT` slots ahead of valid neighbours, and the Rust-side
        // `is_finite` filter runs too late to give those slots back (#2313).
        // Postgres holds NaN equal to itself, so `<> 'NaN'` is the test.
        let mut param = 4;
        let sql = pgvector_knn_sql(true, " AND tenant_id = $3", Some(0.5), &mut param);
        let nan = sql.find("score <> 'NaN'::double precision").expect(&sql);
        let threshold = sql.find("AND score >= $4::double precision").expect(&sql);
        let order = sql.find("ORDER BY score DESC").expect(&sql);
        assert!(nan < order && threshold < order, "{sql}");
        assert_eq!(param, 5, "the threshold takes one slot before the limit");
        assert!(sql.ends_with("LIMIT $5"), "{sql}");
        assert!(
            !sql.contains("= (embedding_vec <=>"),
            "a self-equality test keeps NaN in Postgres: {sql}"
        );
    }

    #[test]
    fn an_unconditional_upsert_clears_the_tombstone_in_the_same_statement() {
        // Two statements let a delete interleave: the upsert commits, the
        // delete commits (document removed, tombstone written), and the
        // trailing clear then erases that NEWER tombstone while the document
        // stays absent — leaving a backfill able to see neither and resurrect
        // the record. One statement admits only the two consistent
        // serializations.
        let row = || UpsertRow {
            columns: "$1, $4, $5, $2, $6::jsonb, $7, to_tsvector('simple', ''), \
                      $8::double precision[]"
                .to_owned(),
            record_id_param: "$4".to_owned(),
        };
        let sql = upsert_sql(&[row()], "", "", 9, None);
        assert!(
            sql.starts_with("WITH upserted AS ("),
            "the upsert and the tombstone clear must be one statement: {sql}"
        );
        assert!(
            sql.contains(&format!("DELETE FROM {DELETES_TABLE}")),
            "{sql}"
        );
        assert!(sql.contains("record_id = ANY($9)"), "{sql}");

        // The tombstone clear must lock the ledger rows in ascending
        // `record_id` order — ORDER BY + FOR UPDATE is the only thing that
        // controls Postgres's lock acquisition order — matching `delete()`'s
        // `INSERT ... unnest($2)` order. A bare DELETE ... ANY($n) locks in
        // scan order and deadlocks against an oppositely-ordered delete
        // racing over the same tombstones (#2310).
        let lock_block = sql
            .find(&format!("DELETE FROM {DELETES_TABLE}"))
            .map(|at| &sql[..at])
            .expect("the tombstone-clear DELETE exists");
        assert!(lock_block.contains("ORDER BY record_id"), "{sql}");
        assert!(lock_block.contains("FOR UPDATE"), "{sql}");

        // A watermarked (backfill) write leaves the ledger alone — its batch is
        // older than any tombstone by construction. Clearing it there would
        // undo the very delete the guard is protecting.
        let guarded = upsert_sql(&[row()], "", "", 9, Some(3));
        assert!(
            !guarded.contains(&format!("DELETE FROM {DELETES_TABLE}")),
            "a backfill write must never clear a tombstone: {guarded}"
        );
        assert!(
            guarded.contains(&format!("SELECT 1 FROM {DELETES_TABLE}")),
            "but it must still be blocked by one: {guarded}"
        );

        // Two rows, guarded: joined by UNION ALL, each with its own
        // `record_id` in its own tombstone check, sharing the SAME watermark
        // slot rather than binding it twice.
        let second = UpsertRow {
            columns: "$1, $9, $10, $2, $11::jsonb, $12, to_tsvector('simple', ''), \
                      $13::double precision[]"
                .to_owned(),
            record_id_param: "$9".to_owned(),
        };
        let multi = upsert_sql(&[row(), second], "", "", 99, Some(3));
        assert_eq!(multi.matches(" UNION ALL ").count(), 1, "{multi}");
        assert_eq!(multi.matches("$3::timestamptz").count(), 3, "{multi}");
        assert!(multi.contains("record_id = $4"), "{multi}");
        assert!(multi.contains("record_id = $9"), "{multi}");
    }

    #[test]
    fn an_upsert_keeps_each_large_column_that_did_not_change() {
        // A reindex that changes nothing a search reads must not store new
        // copies of the large columns: each one keeps its stored datum when it
        // equals the incoming value. `updated_at` still moves on every write,
        // because the backfill watermark compares against it.
        let row = UpsertRow {
            columns: "$1, $4, $5, $2, $6::jsonb, $7, to_tsvector('simple', ''), \
                      $8::double precision[], $9::vector"
                .to_owned(),
            record_id_param: "$4".to_owned(),
        };
        let vec_update = keep_unchanged("embedding_vec");
        for sql in [
            upsert_sql(
                std::slice::from_ref(&row),
                ", embedding_vec",
                &vec_update,
                10,
                None,
            ),
            upsert_sql(
                std::slice::from_ref(&row),
                ", embedding_vec",
                &vec_update,
                10,
                Some(3),
            ),
        ] {
            for column in [
                "fields",
                "content",
                "search_vector",
                "embedding",
                "embedding_vec",
            ] {
                assert!(
                    sql.contains(&format!(
                        "{column} = CASE WHEN {DOCUMENTS_TABLE}.{column} IS DISTINCT FROM \
                         EXCLUDED.{column} THEN EXCLUDED.{column} ELSE {DOCUMENTS_TABLE}.{column} END"
                    )),
                    "{column} must keep its stored value when unchanged: {sql}"
                );
            }
            assert!(sql.contains("tenant_id = EXCLUDED.tenant_id"), "{sql}");
            assert!(sql.contains("language = EXCLUDED.language"), "{sql}");
            assert!(sql.contains("updated_at = NOW()"), "{sql}");
        }
    }

    #[test]
    fn delete_binds_its_ledger_ids_in_ascending_order() {
        // `delete()`'s `INSERT ... unnest($2)` acquires tombstone rows in
        // array order, so the bound array must be ascending to match the
        // unconditional batch's `ORDER BY record_id FOR UPDATE` tombstone
        // clear — opposite orders on the two paths deadlock (#2310).
        assert_eq!(ascending_ids(&[3, 1, 2]), vec![1, 2, 3]);
        assert_eq!(ascending_ids(&[1, 2, 3]), vec![1, 2, 3]);
        assert_eq!(ascending_ids(&[5, 5, 1]), vec![1, 5, 5]);
        assert_eq!(ascending_ids(&[]), Vec::<i64>::new());
    }

    #[test]
    fn a_min_score_is_bound_so_the_statement_cache_stays_bounded() {
        // The property that matters is not "the value is correct" but "the SQL
        // TEXT does not vary with the value" — diesel's statement cache is
        // keyed on that text and never evicts, so a request-controlled
        // threshold would otherwise leak one permanent prepared statement per
        // distinct value.
        let expr = "(1 - (embedding_vec <=> $2::vector))::double precision";
        let mut a = 5;
        let mut b = 5;
        let first = score_threshold_sql(expr, Some(0.25), &mut a);
        let second = score_threshold_sql(expr, Some(0.999_999), &mut b);
        assert_eq!(
            first, second,
            "two thresholds must produce ONE statement, not two"
        );
        assert_eq!(a, b, "and consume the same parameter slot");
        assert!(first.contains("$5"), "{first}");
        assert!(
            !first.contains("0.25"),
            "the value must not reach the SQL text: {first}"
        );

        // No bound: no fragment, no parameter consumed.
        let mut param = 5;
        assert!(score_threshold_sql(expr, None, &mut param).is_empty());
        assert_eq!(param, 5);

        // Non-finite: dropped rather than bound. `>= NaN` matches nothing.
        let mut param = 5;
        assert!(score_threshold_sql(expr, Some(f32::NAN), &mut param).is_empty());
        assert!(score_threshold_sql(expr, Some(f32::INFINITY), &mut param).is_empty());
        assert_eq!(param, 5);

        // The fragment and its bind must agree on whether a slot was used —
        // a disagreement would shift every later parameter by one.
        for candidate in [None, Some(0.5), Some(f32::NAN), Some(f32::INFINITY)] {
            let mut param = 5;
            let emitted = !score_threshold_sql(expr, candidate, &mut param).is_empty();
            assert_eq!(
                emitted,
                score_threshold_bind(candidate).is_some(),
                "fragment/bind disagreement for {candidate:?}"
            );
            assert_eq!(param, if emitted { 6 } else { 5 });
        }
    }

    #[test]
    fn ts_rank_weights_track_the_framework_factors() {
        // Postgres' own default is `{0.1, 0.2, 0.4, 1.0}`; the framework's
        // contract normalizes to `{0.1, 0.2, 0.5, 1.0}`. `B` is the one that
        // differs, which is precisely the weight `#[searchable(weight = "B")]`
        // gives a body field — so leaving it defaulted makes Postgres rank
        // differently from `MemorySearchBackend` on the most common model
        // shape there is.
        use autumn_web::search::weight_factor;

        // Compared numerically, not as text: a string comparison would depend
        // on float formatting (`1.0` renders as `1`) and a fixed-precision
        // format would hide a genuine drift in a small ratio.
        let declared = parse_vector(
            TS_RANK_WEIGHTS
                .trim_end_matches("::float4[]")
                .trim_matches('\''),
        );
        let top = weight_factor('A');
        let expected: Vec<f32> = ['D', 'C', 'B', 'A']
            .into_iter()
            .map(|weight| weight_factor(weight) / top)
            .collect();
        assert_eq!(
            declared.len(),
            expected.len(),
            "ts_rank_cd takes exactly {{D, C, B, A}}: {TS_RANK_WEIGHTS}"
        );
        for (index, (got, want)) in declared.iter().zip(&expected).enumerate() {
            assert!(
                (got - want).abs() < 1e-6,
                "weight {} is {got}, expected {want} — the SQL array must stay in step with \
                 `weight_factor`",
                ['D', 'C', 'B', 'A'][index]
            );
        }
    }

    #[test]
    fn array_literals_round_trip() {
        let vector = vec![1.0_f32, -0.5, 0.25];
        assert_eq!(parse_vector(&array_literal(&vector)), vector);
        assert_eq!(parse_vector(&vector_literal(&vector)), vector);
    }

    #[test]
    fn non_finite_values_never_produce_invalid_sql() {
        let literal = array_literal(&[f32::NAN, f32::INFINITY, 1.0]);
        assert_eq!(literal, "{0,0,1}");
        assert!(!literal.contains("NaN"));
        assert!(!literal.contains("inf"));
    }

    #[test]
    fn parsing_tolerates_empty_and_malformed_elements() {
        assert!(parse_vector("{}").is_empty());
        assert!(parse_vector("[]").is_empty());
        assert_eq!(parse_vector("{1, ,2}"), vec![1.0, 2.0]);
        assert_eq!(parse_vector("{1,oops,2}"), vec![1.0, 2.0]);
    }

    #[test]
    fn an_empty_filter_adds_no_predicate() {
        let mut param = 2;
        let mut binds = Vec::new();
        assert_eq!(
            filter_sql(
                &definition(),
                &SearchFilter::default(),
                &mut param,
                &mut binds
            ),
            ""
        );
        assert_eq!(param, 2);
        assert!(binds.is_empty());
    }

    #[test]
    fn a_tenant_filter_binds_its_value_rather_than_interpolating_it() {
        let mut param = 2;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default().tenant("acme'; DROP TABLE users; --"),
            &mut param,
            &mut binds,
        );
        assert_eq!(sql, " AND tenant_id = $2");
        assert_eq!(
            binds,
            vec![Bound::Text("acme'; DROP TABLE users; --".to_owned())]
        );
        assert_eq!(param, 3);
    }

    #[test]
    fn an_empty_allowlist_renders_a_fail_closed_predicate() {
        let mut param = 2;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default().allow_ids(Vec::<i64>::new()),
            &mut param,
            &mut binds,
        );
        assert!(sql.contains("AND FALSE"), "{sql}");
    }

    #[test]
    fn id_lists_are_bound_as_arrays_never_interpolated() {
        let mut param = 2;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default()
                .allow_ids([1_i64, 2])
                .exclude_ids([3_i64]),
            &mut param,
            &mut binds,
        );
        // Bound arrays, not interpolated `IN (…)` lists: the literal form
        // would mint a distinct (never-evicted) prepared statement for every
        // distinct id set a caller happens to filter on.
        assert!(sql.contains("record_id = ANY($2)"), "{sql}");
        assert!(sql.contains("NOT (record_id = ANY($3))"), "{sql}");
        assert!(
            !sql.contains("IN ("),
            "ids must never be interpolated: {sql}"
        );
        assert_eq!(binds, vec![Bound::Ids(vec![1, 2]), Bound::Ids(vec![3])]);
    }

    #[test]
    fn equals_predicates_bind_values_and_number_parameters_in_order() {
        let mut param = 4;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default()
                .equals("title", "Hello")
                .equals("body", "World"),
            &mut param,
            &mut binds,
        );
        // BTreeMap iterates in key order: body, then title.
        assert!(sql.contains("fields ->> 'body' = $4"), "{sql}");
        assert!(sql.contains("fields ->> 'title' = $5"), "{sql}");
        assert_eq!(
            binds,
            vec![
                Bound::Text("World".to_owned()),
                Bound::Text("Hello".to_owned())
            ]
        );
        assert_eq!(param, 6);
    }

    #[test]
    fn an_undeclared_equals_key_never_reaches_sql() {
        // A field name is an IDENTIFIER position. Left unchecked, a
        // request-supplied facet key like `title' = 'x' OR '1'='1` would close
        // the quote and OR away the tenant and allowlist predicates that
        // precede it — widening past the visibility filter, not merely
        // injecting. It must fail closed instead.
        let mut param = 4;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default().equals("title' = 'x' OR '1'='1", "boom"),
            &mut param,
            &mut binds,
        );

        assert_eq!(sql, " AND FALSE", "{sql}");
        assert!(!sql.contains("OR"), "{sql}");
        assert!(binds.is_empty(), "nothing may be bound for a dropped key");
        assert_eq!(param, 4, "the parameter counter must not advance");
    }

    #[test]
    fn an_undeclared_key_does_not_disturb_the_numbering_of_declared_ones() {
        let mut param = 4;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default()
                .equals("aaa_not_a_field", "x")
                .equals("title", "Hello"),
            &mut param,
            &mut binds,
        );

        // BTreeMap order puts the bogus key first; the real one must still
        // bind at $4.
        assert!(sql.contains("fields ->> 'title' = $4"), "{sql}");
        assert!(sql.contains("AND FALSE"), "{sql}");
        assert_eq!(binds, vec![Bound::Text("Hello".to_owned())]);
        assert_eq!(param, 5);
    }

    #[test]
    fn the_reserved_tenant_key_is_still_honoured() {
        let mut param = 2;
        let mut binds = Vec::new();
        let sql = filter_sql(
            &definition(),
            &SearchFilter::default().equals(crate::backend::TENANT_FILTER_KEY, "acme"),
            &mut param,
            &mut binds,
        );
        assert_eq!(sql, " AND tenant_id = $2");
        assert_eq!(binds, vec![Bound::Text("acme".to_owned())]);
    }

    #[test]
    fn the_fields_projection_casts_the_whole_merge_not_just_the_last_chunk() {
        // `::` binds tighter than `||`, so an unparenthesized
        // `a || b::text` would cast only `b` and stop being a jsonb merge.
        const PAIRS_PER_CHUNK: usize = 40;

        // Under the chunk boundary: one call, still parenthesized.
        let single = fields_projection(&definition());
        assert!(single.starts_with("(jsonb_build_object("), "{single}");
        assert!(single.ends_with(")::text"), "{single}");
        assert_eq!(single.matches("jsonb_build_object(").count(), 1);

        // Past it: several calls merged with `||`, and the cast must apply to
        // the whole expression.
        let fields: Vec<SearchIndexField> = (0..=(PAIRS_PER_CHUNK * 2))
            .map(|i| SearchIndexField::new(format!("field_{i}").leak(), 'D'))
            .collect();
        let mut wide = definition();
        wide.fields = std::borrow::Cow::Owned(fields);
        wide.embed_field = None;

        let projection = fields_projection(&wide);
        assert_eq!(
            projection.matches("jsonb_build_object(").count(),
            3,
            "81 pairs at 40/chunk is 3 calls: {projection}"
        );
        assert!(projection.contains(" || "), "{projection}");
        assert!(projection.starts_with('('), "{projection}");
        assert!(projection.ends_with(")::text"), "{projection}");
        // The cast must not sit directly on a chunk.
        assert!(
            !projection.contains(")::text ||"),
            "the cast must wrap the merge, not a chunk: {projection}"
        );
    }

    #[test]
    fn an_empty_field_list_still_yields_valid_json() {
        let mut empty = definition();
        empty.fields = std::borrow::Cow::Borrowed(&[]);
        assert_eq!(fields_projection(&empty), "'{}'::jsonb::text");
    }

    #[test]
    fn an_invalid_definition_is_rejected_before_any_sql_is_built() {
        let mut bad = definition();
        bad.name = "articles\"; DROP TABLE users; --";
        assert!(matches!(checked(&bad), Err(SearchError::InvalidIndex(_))));
        assert!(checked(&definition()).is_ok());
    }

    #[test]
    fn the_schema_is_idempotent_by_construction() {
        for statement in SCHEMA_STATEMENTS {
            let statement = statement.trim_start();
            assert!(
                statement.contains("IF NOT EXISTS") || statement.starts_with("CREATE OR REPLACE"),
                "not idempotent: {statement}"
            );
        }
    }

    #[test]
    fn a_store_without_a_pool_reports_the_missing_configuration() {
        let store = PostgresSearchStore::new(None);
        let Err(error) = store.pool() else {
            panic!("a store with no installed pool must not report one");
        };
        // On SQLite, the backend refusal comes first (#2539 §5).
        let expected = autumn_web::backend_select! {
            pg => { "database.primary_url" },
            sqlite => { "SQLite" },
        };
        assert!(error.to_string().contains(expected), "{error}");
        assert!(store.vector_mode().is_none());
    }

    #[test]
    fn vector_mode_reports_whether_pgvector_is_in_use() {
        assert!(VectorMode::PgVector { dimensions: 4 }.is_pgvector());
        assert!(!VectorMode::Array.is_pgvector());
    }
}
