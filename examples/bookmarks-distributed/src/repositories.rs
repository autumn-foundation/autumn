use std::sync::Arc;

use autumn_web::extract::Path;
use autumn_web::lock::Lock;
use autumn_web::prelude::*;
use diesel::OptionalExtension;
use diesel::QueryableByName;
use diesel::prelude::*;
use diesel::result::{Error as DieselError, QueryResult};
use diesel::sql_types::{Array, BigInt, Text};
use diesel_async::AsyncPgConnection;
use diesel_async::RunQueryDsl;
use diesel_async::pooled_connection::deadpool::Pool;

use crate::models::{Bookmark, NewBookmark, UpdateBookmark};
use crate::schema::bookmarks;
use crate::state::DistributedState;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BookmarkRepository;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolRole {
    Primary,
    Replica,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookmarkOperation {
    FindAll,
    FindByTag,
    FindById,
    FindAliveInShard,
    Save,
    Update,
    DeleteById,
    MarkDead,
}

pub(crate) const LINK_CHECKER_SHARD_COUNT: u32 = 16;

#[derive(Debug, QueryableByName)]
struct AliveBookmarkRow {
    #[diesel(sql_type = BigInt)]
    id: i64,
    #[diesel(sql_type = Text)]
    url: String,
}

impl BookmarkRepository {
    #[must_use]
    pub const fn role_for(operation: BookmarkOperation) -> PoolRole {
        match operation {
            BookmarkOperation::FindAll
            | BookmarkOperation::FindByTag
            | BookmarkOperation::FindById
            | BookmarkOperation::FindAliveInShard => PoolRole::Replica,
            BookmarkOperation::Save
            | BookmarkOperation::Update
            | BookmarkOperation::DeleteById
            | BookmarkOperation::MarkDead => PoolRole::Primary,
        }
    }

    #[must_use]
    pub(crate) fn shard_ids() -> std::ops::Range<u32> {
        0..LINK_CHECKER_SHARD_COUNT
    }

    /// The distributed-lock name that guards a single link-checker shard.
    ///
    /// Each shard runs on exactly one replica at a time; the name is stable per
    /// shard so every replica contends on the same lock.
    #[must_use]
    pub(crate) fn shard_lock_name(shard: u32) -> String {
        format!("link-checker:shard:{shard}")
    }

    /// Build the [`Lock`] that guards link-checker `shard`.
    ///
    /// Advisory locks must be taken on the primary so all replicas contend on
    /// the same server; this uses the primary pool accordingly.
    pub(crate) fn shard_lock(shard: u32) -> AutumnResult<Lock> {
        let state = Self::distributed_state()?;
        let pool = Self::pool(&state, PoolRole::Primary).clone();
        Ok(Lock::new(pool, Self::shard_lock_name(shard)))
    }

    fn distributed_state() -> AutumnResult<Arc<DistributedState>> {
        DistributedState::global().ok_or_else(|| {
            AutumnError::service_unavailable_msg("distributed state is not installed")
        })
    }

    fn pool(state: &DistributedState, role: PoolRole) -> &Pool<AsyncPgConnection> {
        match role {
            PoolRole::Primary => state.pools.primary(),
            PoolRole::Replica => state.pools.replica(),
        }
    }

    /// Resolve the pool `operation` should actually use, honoring
    /// `database.read_your_writes`.
    ///
    /// This repository predates the `#[repository(...)]` macro (it hand-rolls
    /// pool selection for finer-grained shard-lease control), so it doesn't
    /// get RYWW's generated-code wiring for free — it opts in explicitly via
    /// the same public `is_pinned` call the macro emits. A replica-eligible
    /// read is redirected to primary while the current request (or session,
    /// depending on `read_your_writes` mode) is pinned; `role_for`'s answer
    /// is otherwise final. Split out from [`Self::conn`] so this decision is
    /// testable without a live pool.
    fn effective_role(operation: BookmarkOperation) -> PoolRole {
        let role = Self::role_for(operation);
        if role == PoolRole::Replica && autumn_web::read_your_writes::is_pinned() {
            autumn_web::read_your_writes::note_pin_redirect();
            PoolRole::Primary
        } else {
            role
        }
    }

    /// Whether `operation` is a genuine write that should call `mark_write()`.
    ///
    /// Split out from [`Self::conn`] so that's testable without a live pool.
    const fn is_write(operation: BookmarkOperation) -> bool {
        matches!(
            operation,
            BookmarkOperation::Save
                | BookmarkOperation::Update
                | BookmarkOperation::DeleteById
                | BookmarkOperation::MarkDead
        )
    }

    /// Acquire a connection for `operation` from the pool [`Self::effective_role`]
    /// selects. Only genuine writes call `mark_write()` — mirroring the
    /// macro's "mark only after a successful primary acquire" behavior —
    /// not every pin-redirected read.
    async fn conn(
        operation: BookmarkOperation,
    ) -> AutumnResult<diesel_async::pooled_connection::deadpool::Object<AsyncPgConnection>> {
        let role = Self::effective_role(operation);
        let state = Self::distributed_state()?;
        let pool = Self::pool(&state, role);
        let conn = pool.get().await.map_err(AutumnError::from)?;
        if Self::is_write(operation) {
            autumn_web::read_your_writes::mark_write();
        }
        Ok(conn)
    }

    fn missing_bookmark_error(operation: &'static str, id: i64) -> AutumnError {
        AutumnError::not_found_msg(format!(
            "bookmark with id {id} not found during {operation}"
        ))
    }

    fn finish_update_result(result: QueryResult<Bookmark>, id: i64) -> AutumnResult<Bookmark> {
        result.map_err(|error| match error {
            DieselError::NotFound => Self::missing_bookmark_error("update", id),
            other => AutumnError::from(other),
        })
    }

    pub async fn find_all(&self) -> AutumnResult<Vec<Bookmark>> {
        let mut conn = Self::conn(BookmarkOperation::FindAll).await?;
        bookmarks::table
            .load::<Bookmark>(&mut conn)
            .await
            .map_err(AutumnError::from)
    }

    pub async fn find_alive_in_shard(&self, shard: u32) -> AutumnResult<Vec<(i64, String)>> {
        let mut conn = Self::conn(BookmarkOperation::FindAliveInShard).await?;
        diesel::sql_query(
            "SELECT id, url FROM bookmarks WHERE alive = true AND (id % $1) = $2 ORDER BY id",
        )
        .bind::<BigInt, _>(i64::from(LINK_CHECKER_SHARD_COUNT))
        .bind::<BigInt, _>(i64::from(shard))
        .load::<AliveBookmarkRow>(&mut conn)
        .await
        .map(|rows| rows.into_iter().map(|row| (row.id, row.url)).collect())
        .map_err(AutumnError::from)
    }

    pub async fn find_by_tag(&self, tag: String) -> AutumnResult<Vec<Bookmark>> {
        let mut conn = Self::conn(BookmarkOperation::FindByTag).await?;
        bookmarks::table
            .filter(bookmarks::tag.eq(tag))
            .load::<Bookmark>(&mut conn)
            .await
            .map_err(AutumnError::from)
    }

    pub async fn find_by_id(&self, id: i64) -> AutumnResult<Option<Bookmark>> {
        let mut conn = Self::conn(BookmarkOperation::FindById).await?;
        bookmarks::table
            .find(id)
            .first::<Bookmark>(&mut conn)
            .await
            .optional()
            .map_err(AutumnError::from)
    }

    pub async fn save(&self, new: &NewBookmark) -> AutumnResult<Bookmark> {
        let mut conn = Self::conn(BookmarkOperation::Save).await?;
        diesel::insert_into(bookmarks::table)
            .values(new)
            .get_result::<Bookmark>(&mut conn)
            .await
            .map_err(AutumnError::from)
    }

    pub async fn update(&self, id: i64, changes: &UpdateBookmark) -> AutumnResult<Bookmark> {
        let mut conn = Self::conn(BookmarkOperation::Update).await?;
        let changeset = changes.__to_changeset();
        let result = diesel::update(bookmarks::table.find(id))
            .set(&changeset)
            .get_result::<Bookmark>(&mut conn)
            .await
            .optional_empty_changeset();
        // A request with no known field changes nothing: return the row as it is.
        let result = match result {
            Ok(Some(bookmark)) => Ok(bookmark),
            Ok(None) => bookmarks::table.find(id).first(&mut conn).await,
            Err(error) => Err(error),
        };
        Self::finish_update_result(result, id)
    }

    pub async fn delete_by_id(&self, id: i64) -> AutumnResult<()> {
        let mut conn = Self::conn(BookmarkOperation::DeleteById).await?;
        let affected = diesel::delete(bookmarks::table.find(id))
            .execute(&mut conn)
            .await
            .map_err(AutumnError::from)?;
        if affected == 0 {
            return Err(Self::missing_bookmark_error("delete", id));
        }
        Ok(())
    }

    /// Mark every `(id, url)` in `dead` dead, in one round trip -- but only
    /// the rows whose *current* `url` still matches the URL that was probed.
    ///
    /// A row is skipped, silently, when: it's already dead (replica lag, a
    /// concurrent probe, or a concurrent delete can make a row disappear
    /// from `alive = true` after the task observed it), or its `url` has
    /// changed since the probe -- `PUT /api/bookmarks/{id}` can repair a
    /// bookmark's URL mid-scan (it never touches `alive`, so the row is
    /// still a candidate `alive = true` match by id alone), and a repaired
    /// URL was never itself probed, so it must not be the one this batch
    /// marks dead. The caller gets back how many rows it actually flipped.
    pub async fn mark_dead_many(&self, dead: &[(i64, String)]) -> AutumnResult<usize> {
        if dead.is_empty() {
            return Ok(0);
        }
        let mut conn = Self::conn(BookmarkOperation::MarkDead).await?;
        let ids: Vec<i64> = dead.iter().map(|(id, _)| *id).collect();
        let urls: Vec<&str> = dead.iter().map(|(_, url)| url.as_str()).collect();
        diesel::sql_query(
            "UPDATE bookmarks AS b SET alive = false \
             FROM unnest($1::bigint[], $2::text[]) AS d(id, url) \
             WHERE b.id = d.id AND b.url = d.url AND b.alive = true",
        )
        .bind::<Array<BigInt>, _>(ids)
        .bind::<Array<Text>, _>(urls)
        .execute(&mut conn)
        .await
        .map_err(AutumnError::from)
    }

    pub async fn count_all(&self) -> AutumnResult<i64> {
        let mut conn = Self::conn(BookmarkOperation::FindAll).await?;
        bookmarks::table
            .count()
            .get_result::<i64>(&mut conn)
            .await
            .map_err(AutumnError::from)
    }
}

/// Returns the total number of bookmarks, cached for 30 s across all replicas.
///
/// When `RedisCachePlugin` is active (docker profile) this count is shared
/// across all replicas so only one DB round-trip happens per 30-second window,
/// regardless of which replica receives the request.
#[cached(ttl = "30s", result)]
pub async fn cached_bookmark_count() -> AutumnResult<i64> {
    BookmarkRepository.count_all().await
}

#[get("/api/bookmarks/count")]
pub async fn bookmark_api_count() -> AutumnResult<Json<i64>> {
    // `cached_bookmark_count()`'s TTL cache is global (unkeyed by session),
    // so it would silently defeat RYWW: a client pinned to primary after a
    // write must see a live count, not whatever was cached — possibly from
    // the replica, possibly from before the write — up to 30s ago.
    if autumn_web::read_your_writes::is_pinned() {
        return Ok(Json(BookmarkRepository.count_all().await?));
    }
    Ok(Json(cached_bookmark_count().await?))
}

#[get("/api/bookmarks")]
pub async fn bookmark_api_list() -> AutumnResult<Json<Vec<Bookmark>>> {
    let repo = BookmarkRepository;
    Ok(Json(repo.find_all().await?))
}

#[get("/api/bookmarks/{id}")]
pub async fn bookmark_api_get(Path(id): Path<i64>) -> AutumnResult<Json<Bookmark>> {
    let repo = BookmarkRepository;
    let record = repo
        .find_by_id(id)
        .await?
        .ok_or_else(|| AutumnError::not_found_msg(format!("bookmark with id {id} not found")))?;
    Ok(Json(record))
}

#[post("/api/bookmarks")]
pub async fn bookmark_api_create(
    Json(new): Json<NewBookmark>,
) -> AutumnResult<(autumn_web::reexports::http::StatusCode, Json<Bookmark>)> {
    let repo = BookmarkRepository;
    let record = repo.save(&new).await?;
    Ok((
        autumn_web::reexports::http::StatusCode::CREATED,
        Json(record),
    ))
}

#[put("/api/bookmarks/{id}")]
pub async fn bookmark_api_update(
    Path(id): Path<i64>,
    Json(changes): Json<UpdateBookmark>,
) -> AutumnResult<Json<Bookmark>> {
    let repo = BookmarkRepository;
    Ok(Json(repo.update(id, &changes).await?))
}

#[delete("/api/bookmarks/{id}")]
pub async fn bookmark_api_delete(
    Path(id): Path<i64>,
) -> AutumnResult<autumn_web::reexports::http::StatusCode> {
    let repo = BookmarkRepository;
    repo.delete_by_id(id).await?;
    Ok(autumn_web::reexports::http::StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::{BookmarkOperation, BookmarkRepository, LINK_CHECKER_SHARD_COUNT, PoolRole};
    use crate::config::DistributedConfig;
    use crate::db::create_dual_pools;
    use crate::models::{NewBookmark, UpdateBookmark};
    use crate::state::DistributedState;
    use autumn_web::config::ReadYourWrites;
    use autumn_web::read_your_writes::{RequestPin, mark_write, scope};
    use autumn_web::test::TestDb;
    use diesel::result::Error as DieselError;
    use std::sync::Arc;

    #[test]
    fn read_operations_use_replica_and_writes_use_primary() {
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::FindAll),
            PoolRole::Replica
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::FindByTag),
            PoolRole::Replica
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::FindById),
            PoolRole::Replica
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::FindAliveInShard),
            PoolRole::Replica
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::Save),
            PoolRole::Primary
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::Update),
            PoolRole::Primary
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::DeleteById),
            PoolRole::Primary
        );
        assert_eq!(
            BookmarkRepository::role_for(BookmarkOperation::MarkDead),
            PoolRole::Primary
        );
    }

    #[test]
    fn writes_are_all_marked() {
        for op in [
            BookmarkOperation::Save,
            BookmarkOperation::Update,
            BookmarkOperation::DeleteById,
            BookmarkOperation::MarkDead,
        ] {
            assert!(BookmarkRepository::is_write(op), "{op:?} must mark a write");
        }
    }

    // ── RYWW wiring (BookmarkRepository::effective_role) ────────────────────
    //
    // This repository predates the `#[repository(...)]` macro, so it doesn't
    // get RYWW's pin-checking for free — it opts in explicitly in `conn()`.
    // These tests exercise that opt-in against the same public `is_pinned`
    // task-local the framework's own generated code and RYW middleware use
    // (see `crates/autumn-web/src/read_your_writes.rs`), without needing a live pool —
    // the full write-then-read path is covered by
    // `tests/system/smoke.rs::bookmarks_distributed_read_your_own_write_after_create`.

    #[tokio::test]
    async fn effective_role_replica_reads_stay_on_replica_with_no_pin() {
        assert_eq!(
            BookmarkRepository::effective_role(BookmarkOperation::FindAll),
            PoolRole::Replica,
            "outside any RYWW scope, reads must keep going to the replica"
        );
    }

    #[tokio::test]
    async fn effective_role_replica_reads_stay_on_replica_before_a_write() {
        let pin = RequestPin::new(ReadYourWrites::Request);
        scope(pin, async {
            assert_eq!(
                BookmarkRepository::effective_role(BookmarkOperation::FindAll),
                PoolRole::Replica,
                "a pin scope alone (no write yet) must not redirect reads"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn effective_role_redirects_replica_reads_to_primary_after_a_write() {
        let pin = RequestPin::new(ReadYourWrites::Request);
        scope(pin, async {
            mark_write();
            assert_eq!(
                BookmarkRepository::effective_role(BookmarkOperation::FindAll),
                PoolRole::Primary,
                "a replica-eligible read after a write must redirect to primary"
            );
            assert_eq!(
                BookmarkRepository::effective_role(BookmarkOperation::FindByTag),
                PoolRole::Primary
            );
        })
        .await;
    }

    #[tokio::test]
    async fn effective_role_ignores_the_pin_when_read_your_writes_is_off() {
        let pin = RequestPin::new(ReadYourWrites::Off);
        scope(pin, async {
            mark_write();
            assert_eq!(
                BookmarkRepository::effective_role(BookmarkOperation::FindAll),
                PoolRole::Replica,
                "off mode must never redirect, even after a write"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn effective_role_writes_always_target_primary_regardless_of_pin_state() {
        assert_eq!(
            BookmarkRepository::effective_role(BookmarkOperation::Save),
            PoolRole::Primary,
            "writes are already Primary via role_for, pin or not"
        );
        let pin = RequestPin::new(ReadYourWrites::Request);
        scope(pin, async {
            mark_write();
            assert_eq!(
                BookmarkRepository::effective_role(BookmarkOperation::Save),
                PoolRole::Primary
            );
        })
        .await;
    }

    #[test]
    fn bookmark_shards_wrap_across_fixed_partition_count() {
        assert_eq!(LINK_CHECKER_SHARD_COUNT, 16);
        let shard_count = i64::from(LINK_CHECKER_SHARD_COUNT);

        assert_eq!(0_i64.rem_euclid(shard_count), 0);
        assert_eq!(15_i64.rem_euclid(shard_count), 15);
        assert_eq!(16_i64.rem_euclid(shard_count), 0);
        assert_eq!(31_i64.rem_euclid(shard_count), 15);
    }

    #[test]
    fn shard_lock_names_are_stable_and_distinct_per_shard() {
        assert_eq!(
            BookmarkRepository::shard_lock_name(0),
            BookmarkRepository::shard_lock_name(0)
        );
        assert_ne!(
            BookmarkRepository::shard_lock_name(0),
            BookmarkRepository::shard_lock_name(15)
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn shard_lock_is_exclusive_and_reacquirable() {
        let db = TestDb::shared().await;
        let config = DistributedConfig::from_urls(db.url(), db.url()).with_pool_sizes(2, 2);
        let pools = create_dual_pools(&config).expect("test pools should build");
        let state = Arc::new(DistributedState::new(config, pools));
        state
            .install_global()
            .expect("distributed state should install");

        let shard = 3;
        let guard = BookmarkRepository::shard_lock(shard)
            .expect("shard lock should build")
            .try_lock()
            .await
            .expect("first acquire should not error")
            .expect("first acquire should obtain the lock");

        let second_attempt = BookmarkRepository::shard_lock(shard)
            .expect("shard lock should build")
            .try_lock()
            .await
            .expect("second acquire should not error");
        assert!(
            second_attempt.is_none(),
            "the shard lock should remain exclusive while held"
        );

        guard.release().await.expect("release should succeed");

        let reacquired = BookmarkRepository::shard_lock(shard)
            .expect("shard lock should build")
            .try_lock()
            .await
            .expect("shard should be reacquirable after release");
        assert!(
            reacquired.is_some(),
            "the shard lock should be available again after release"
        );
    }

    #[tokio::test]
    #[ignore = "requires Docker (testcontainers)"]
    async fn update_with_no_fields_returns_the_bookmark() {
        use diesel::Connection as _;
        use diesel_migrations::MigrationHarness as _;

        let db = TestDb::shared().await;
        let url = db.url().to_owned();
        tokio::task::spawn_blocking(move || {
            diesel::PgConnection::establish(&url)
                .expect("sync connection")
                .run_pending_migrations(crate::MIGRATIONS)
                .expect("migrations should apply");
        })
        .await
        .expect("migration task");
        let config = DistributedConfig::from_urls(db.url(), db.url()).with_pool_sizes(2, 2);
        let pools = create_dual_pools(&config).expect("test pools should build");
        Arc::new(DistributedState::new(config, pools))
            .install_global()
            .expect("distributed state should install");

        let repo = BookmarkRepository;
        let saved = repo
            .save(&NewBookmark {
                url: "https://example.com".to_string(),
                title: "x".to_string(),
                tag: "t".to_string(),
            })
            .await
            .expect("save");
        let empty = UpdateBookmark::default();

        let updated = repo.update(saved.id, &empty).await.expect("update");
        assert_eq!((updated.id, updated.title.as_str()), (saved.id, "x"));

        let missing = repo.update(-1, &empty).await.expect_err("no such row");
        assert_eq!(missing.status().as_u16(), 404, "{missing}");
    }

    #[test]
    fn update_missing_row_maps_to_explicit_not_found_error() {
        let error = BookmarkRepository::finish_update_result(Err(DieselError::NotFound), 99)
            .expect_err("missing rows should be reported explicitly");

        assert_eq!(
            error.to_string(),
            "bookmark with id 99 not found during update"
        );
    }

    #[tokio::test]
    async fn mark_dead_many_short_circuits_on_empty_ids_without_touching_the_pool() {
        // No `DistributedState::global()` is installed in this test, so a
        // real attempt to acquire a connection would panic with "distributed
        // state is not installed". Reaching `Ok(0)` instead proves the empty
        // case returns before `Self::conn(...)` is ever called.
        let updated = BookmarkRepository
            .mark_dead_many(&[])
            .await
            .expect("an empty batch must not error");

        assert_eq!(updated, 0);
    }

    #[test]
    fn missing_row_errors_are_explicit_for_write_paths() {
        let error = BookmarkRepository::missing_bookmark_error("delete", 99);

        assert_eq!(
            error.to_string(),
            "bookmark with id 99 not found during delete"
        );
    }
}
