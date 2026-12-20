//! Raw SQL whose prepared statement the connection keeps.
//!
//! Diesel never caches a `sql_query`: the text could be built per call, so
//! each execution prepares the statement, runs it and closes it again. That
//! is two round trips and three protocol messages for one statement. A query
//! wrapped in [`cached`] is cached like a DSL query, keyed by its SQL text and
//! bind types, so the second and later runs on a connection are one round
//! trip. On `SQLite` the connection keeps the compiled statement instead of
//! compiling the text again.
//!
//! Only wrap a query whose SQL text comes from a fixed set: every distinct
//! text stays in the connection's statement cache for the connection's life.

use diesel::QueryResult;
use diesel::backend::Backend;
#[cfg(feature = "offline-sync")]
use diesel::connection::LoadConnection;
use diesel::query_builder::{AstPass, Query, QueryFragment, QueryId};
#[cfg(feature = "offline-sync")]
use diesel::sql_types::Untyped;

/// A raw SQL query whose prepared statement is cached. See [`cached`].
#[derive(Debug, Clone)]
#[must_use = "Queries are only executed when calling `execute`, `load` or similar."]
pub struct Cached<Q>(Q);

/// Cache the prepared statement of `query`, a `diesel::sql_query` with its
/// binds, by its SQL text.
///
/// The SQL text must be one of a fixed set, such as a constant or a
/// `format!` of constants. A text built from request data would grow the
/// connection's statement cache without bound.
pub const fn cached<Q>(query: Q) -> Cached<Q> {
    Cached(query)
}

// Only the offline-sync client store runs cached statements on a
// synchronous connection.
#[cfg(feature = "offline-sync")]
impl<Q> Cached<Q> {
    /// Run a statement that returns no rows on a synchronous diesel
    /// connection, keeping its compiled statement.
    ///
    /// Use this instead of `execute` on a synchronous connection. diesel's
    /// synchronous `execute` passes the query on by reference, and the
    /// `&T` impl of `QueryFragment` does not forward
    /// `is_safe_to_cache_prepared`, so the reference reads as an uncached
    /// `sql_query` and the statement is compiled again on every call.
    /// `load` takes the query by value. diesel-async's `execute` reads the
    /// flag from the owned query, so async connections keep using `execute`.
    pub(crate) fn execute_sync<C>(self, conn: &mut C) -> QueryResult<()>
    where
        C: LoadConnection,
        Q: Query<SqlType = Untyped> + QueryFragment<C::Backend>,
        C::Backend: diesel::expression::QueryMetadata<Untyped>,
    {
        for row in conn.load(self)? {
            row?;
        }
        Ok(())
    }
}

impl<DB: Backend, Q: QueryFragment<DB>> QueryFragment<DB> for Cached<Q> {
    fn walk_ast<'b>(&'b self, pass: AstPass<'_, 'b, DB>) -> QueryResult<()> {
        self.0.walk_ast(pass)
    }

    // `sql_query` marks itself unsafe to cache because its text may change
    // per call. The text of a `Cached` query does not (see `cached`), and the
    // cache key is the text itself (`QueryId` is not static), so two
    // different texts never share a statement.
    fn is_safe_to_cache_prepared(&self, _backend: &DB) -> QueryResult<bool> {
        Ok(true)
    }
}

impl<Q> QueryId for Cached<Q> {
    type QueryId = ();

    const HAS_STATIC_QUERY_ID: bool = false;
}

impl<Q: Query> Query for Cached<Q> {
    type SqlType = Q::SqlType;
}

impl<Q> diesel::query_dsl::RunQueryDslSupport for Cached<Q> {}

#[cfg(all(test, feature = "postgres"))]
mod tests {
    use super::*;
    use diesel::pg::Pg;
    use diesel::sql_types::{BigInt, Text};

    #[test]
    fn cached_query_is_safe_to_cache_and_keeps_its_sql() {
        let raw = diesel::sql_query("SELECT $1::TEXT, $2::BIGINT")
            .bind::<Text, _>("a")
            .bind::<BigInt, _>(7_i64);
        assert!(
            !raw.is_safe_to_cache_prepared(&Pg).unwrap(),
            "diesel's sql_query is never cached; this wrapper exists for that"
        );
        let wrapped = cached(raw.clone());
        assert!(wrapped.is_safe_to_cache_prepared(&Pg).unwrap());
        assert_eq!(
            diesel::debug_query::<Pg, _>(&wrapped).to_string(),
            diesel::debug_query::<Pg, _>(&raw).to_string(),
            "same SQL text and binds as the wrapped query"
        );
    }

    #[test]
    fn cached_query_has_no_static_query_id() {
        // A static id would key the cache by type, so two different SQL
        // texts with the same bind types would share one statement.
        const { assert!(!<Cached<diesel::query_builder::SqlQuery> as QueryId>::HAS_STATIC_QUERY_ID) };
        assert!(Cached::<diesel::query_builder::SqlQuery>::query_id().is_none());
    }
}
