//! The scoped query builder: `repo.query()`.
//!
//! A generated repository returns a [`ScopedQuery`] from `query()`. The
//! builder keeps the repository's scope:
//!
//! - the tenant predicate, unless the repository is `across_tenants()`;
//! - the soft-delete filter, unless you call [`ScopedQuery::with_deleted`];
//! - the read route (replica, read-your-writes pin, `on_primary()`), and
//!   through it the shard of the repository.
//!
//! ```rust,ignore
//! let posts = repo
//!     .query()
//!     .filter(Post::votes.gt(100))
//!     .order(Post::published_at.desc())
//!     .limit(20)
//!     .load()
//!     .await?;
//! ```
//!
//! The builder records each step. [`ScopedQuery::load`] builds the scoped
//! base query first and then applies the steps, so the scope is first in the
//! SQL. Each filter goes in parentheses, so an `OR` in a balanced raw SQL
//! fragment cannot escape the scope. Do not put user input in a raw fragment.
//!
//! The builder has no `or_filter`, `select`, join or `group_by`. For those,
//! use raw Diesel. Raw Diesel does not get the scope, so add the tenant and
//! soft-delete filters yourself.

use std::future::Future;
use std::pin::Pin;

use diesel::backend::Backend;
use diesel::expression::{
    AppearsOnTable, BoxableExpression, Expression, TypedExpressionType, ValidGrouping, is_aggregate,
};
use diesel::query_builder::{AstPass, QueryFragment, QueryId};
use diesel::query_dsl::methods::{FilterDsl, LimitDsl, OffsetDsl, OrderDsl, ThenOrderDsl};
use diesel::result::QueryResult;
use diesel::sql_types::{Bool, SqlType};

use crate::AutumnResult;

/// A named scope: a boxed filter that composes with
/// [`ScopedQuery::filter`].
///
/// Write a named scope as a plain associated function of the model:
///
/// ```rust,ignore
/// impl Post {
///     pub fn popular() -> NamedScope<posts::table> {
///         NamedScope::new(Post::votes.gt(100))
///     }
/// }
///
/// let hot = repo.query().filter(Post::popular()).load().await?;
/// ```
///
/// `ST` is the SQL type of the filter. Use `Nullable<Bool>` for a filter on a
/// nullable column. The box is `Send`, so a query that holds a scope can run
/// in a handler.
pub struct NamedScope<T, ST = Bool>(
    Box<dyn BoxableExpression<T, crate::RuntimeBackend, SqlType = ST> + Send>,
);

impl<T, ST> NamedScope<T, ST> {
    /// Box `filter` as a named scope.
    pub fn new<E>(filter: E) -> Self
    where
        E: BoxableExpression<T, crate::RuntimeBackend, SqlType = ST> + Send + 'static,
    {
        Self(Box::new(filter))
    }
}

impl<T, ST> std::fmt::Debug for NamedScope<T, ST> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NamedScope").finish_non_exhaustive()
    }
}

impl<T, ST: SqlType + TypedExpressionType> Expression for NamedScope<T, ST> {
    type SqlType = ST;
}

impl<T, ST> QueryFragment<crate::RuntimeBackend> for NamedScope<T, ST> {
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, crate::RuntimeBackend>) -> QueryResult<()> {
        self.0.walk_ast(out)
    }
}

impl<T, ST> QueryId for NamedScope<T, ST> {
    type QueryId = ();
    const HAS_STATIC_QUERY_ID: bool = false;
}

impl<T, ST> ValidGrouping<()> for NamedScope<T, ST> {
    type IsAggregate = is_aggregate::No;
}

impl<T, ST: SqlType + TypedExpressionType> AppearsOnTable<T> for NamedScope<T, ST> {}

/// The source of a [`ScopedQuery`]: a generated repository.
///
/// The `#[repository]` macro implements this trait. Do not implement it by
/// hand.
#[doc(hidden)]
pub trait ScopedQuerySource: Sync + Sized {
    /// The model that the query loads.
    type Model: Send;

    /// The boxed Diesel query of the repository's table.
    type Query<'q>: Send + 'q
    where
        Self: 'q;

    /// The base query: the table, with the tenant predicate and, unless
    /// `include_deleted` is set, the soft-delete filter.
    ///
    /// # Errors
    ///
    /// Fails when the repository is tenant-scoped and no tenant context is
    /// set, or when the builder cannot keep the scope (an `across_tenants()`
    /// query on a sharded repository).
    fn __autumn_scoped_base(&self, include_deleted: bool) -> AutumnResult<Self::Query<'_>>;

    /// Run `query` on a connection from the repository's read route.
    fn __autumn_scoped_load<'q>(&'q self, query: Self::Query<'q>) -> ScopedLoad<'q, Self::Model>;
}

/// The boxed Diesel query of a [`ScopedQuery`] on `table`, loading `M`.
#[doc(hidden)]
pub type ScopedBoxedQuery<'q, T, M> = diesel::dsl::IntoBoxed<
    'q,
    diesel::dsl::Select<T, diesel::dsl::AsSelect<M, crate::RuntimeBackend>>,
    crate::RuntimeBackend,
>;

/// The future of [`ScopedQuerySource::__autumn_scoped_load`].
#[doc(hidden)]
pub type ScopedLoad<'q, M> = Pin<Box<dyn Future<Output = AutumnResult<Vec<M>>> + Send + 'q>>;

/// The marker of a `soft_delete` repository. It enables
/// [`ScopedQuery::with_deleted`].
#[doc(hidden)]
pub trait SoftDeleteScoped: ScopedQuerySource {}

/// One recorded step of a [`ScopedQuery`].
type Step<'q, S> = Box<
    dyn FnOnce(<S as ScopedQuerySource>::Query<'q>) -> <S as ScopedQuerySource>::Query<'q>
        + Send
        + 'q,
>;

/// A query that keeps the scope of its repository.
///
/// Get one from a generated repository's `query()`. Add steps, then call
/// [`load`](Self::load) or [`first`](Self::first). Nothing runs until then.
///
/// The compiler checks the type of each step. A filter that compares an
/// integer column with a `&str` does not compile.
#[must_use = "a scoped query does nothing until you call `load` or `first`"]
pub struct ScopedQuery<'q, S: ScopedQuerySource + 'q> {
    source: &'q S,
    steps: Vec<Step<'q, S>>,
    include_deleted: bool,
}

impl<'q, S: ScopedQuerySource + 'q> ScopedQuery<'q, S> {
    /// Start a query on `source`. The generated `query()` calls this.
    #[doc(hidden)]
    pub fn new(source: &'q S) -> Self {
        Self {
            source,
            steps: Vec::new(),
            include_deleted: false,
        }
    }

    fn step(mut self, step: impl FnOnce(S::Query<'q>) -> S::Query<'q> + Send + 'q) -> Self {
        self.steps.push(Box::new(step));
        self
    }

    /// Keep only the rows that match `predicate`. More than one `filter`
    /// joins with `AND`.
    ///
    /// The builder puts the predicate in parentheses, after the scope.
    pub fn filter<P>(self, predicate: P) -> Self
    where
        P: Send + 'q,
        S::Query<'q>: FilterDsl<Parenthesized<P>, Output = S::Query<'q>>,
    {
        self.step(move |query| query.filter(Parenthesized(predicate)))
    }

    /// Order the rows by `order`, for example `Post::votes.desc()`. This
    /// replaces an earlier order.
    pub fn order<O>(self, order: O) -> Self
    where
        O: Expression + Send + 'q,
        S::Query<'q>: OrderDsl<O, Output = S::Query<'q>>,
    {
        self.step(move |query| query.order(order))
    }

    /// Add `order` after the current order, for example a tie-breaker.
    pub fn then_order_by<O>(self, order: O) -> Self
    where
        O: Send + 'q,
        S::Query<'q>: ThenOrderDsl<O, Output = S::Query<'q>>,
    {
        self.step(move |query| query.then_order_by(order))
    }

    /// Return at most `limit` rows.
    ///
    /// The type is unsigned, so a negative limit does not compile.
    pub fn limit(self, limit: u32) -> Self
    where
        S::Query<'q>: LimitDsl<Output = S::Query<'q>>,
    {
        self.step(move |query| query.limit(i64::from(limit)))
    }

    /// Skip the first `offset` rows.
    ///
    /// The type is unsigned, so a negative offset does not compile.
    pub fn offset(self, offset: u32) -> Self
    where
        S::Query<'q>: OffsetDsl<Output = S::Query<'q>>,
    {
        self.step(move |query| query.offset(i64::from(offset)))
    }

    /// Run the query and return the rows.
    ///
    /// This method takes `self` by value. Rust selects it before Diesel's
    /// `RunQueryDsl::load` when that trait is in scope.
    ///
    /// # Errors
    ///
    /// Fails when there is no tenant context on a tenant-scoped repository,
    /// when the read route is unavailable, on an `across_tenants()` query on
    /// a sharded repository, and on a database error.
    pub async fn load(self) -> AutumnResult<Vec<S::Model>> {
        let Self {
            source,
            steps,
            include_deleted,
        } = self;
        let query = steps.into_iter().fold(
            source.__autumn_scoped_base(include_deleted)?,
            |query, step| step(query),
        );
        source.__autumn_scoped_load(query).await
    }

    /// Run the query with `LIMIT 1` and return the first row, if any.
    ///
    /// # Errors
    ///
    /// The same errors as [`load`](Self::load).
    pub async fn first(self) -> AutumnResult<Option<S::Model>>
    where
        S::Query<'q>: LimitDsl<Output = S::Query<'q>>,
    {
        Ok(self.limit(1).load().await?.into_iter().next())
    }
}

impl<'q, S: SoftDeleteScoped + 'q> ScopedQuery<'q, S> {
    /// Include the soft-deleted rows. The tenant predicate stays.
    ///
    /// This method exists only on a `soft_delete` repository.
    pub const fn with_deleted(mut self) -> Self {
        self.include_deleted = true;
        self
    }
}

impl<S: ScopedQuerySource> std::fmt::Debug for ScopedQuery<'_, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopedQuery")
            .field("steps", &self.steps.len())
            .field("include_deleted", &self.include_deleted)
            .finish_non_exhaustive()
    }
}

/// A filter in parentheses.
///
/// Diesel joins a new filter to the earlier ones as `earlier AND filter`
/// with no parentheses around `filter`. A raw SQL `a OR b` then reads as
/// `(earlier AND a) OR b`, and `b` escapes the scope. This wrapper writes
/// `(filter)`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Parenthesized<P>(P);

impl<P: Expression> Expression for Parenthesized<P> {
    type SqlType = P::SqlType;
}

impl<P, DB> QueryFragment<DB> for Parenthesized<P>
where
    P: QueryFragment<DB>,
    DB: Backend,
{
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, DB>) -> QueryResult<()> {
        out.push_sql("(");
        self.0.walk_ast(out.reborrow())?;
        out.push_sql(")");
        Ok(())
    }
}

impl<P> QueryId for Parenthesized<P> {
    type QueryId = ();
    const HAS_STATIC_QUERY_ID: bool = false;
}

impl<P: ValidGrouping<GB>, GB> ValidGrouping<GB> for Parenthesized<P> {
    type IsAggregate = P::IsAggregate;
}

impl<P: AppearsOnTable<QS>, QS: ?Sized> AppearsOnTable<QS> for Parenthesized<P> {}

#[cfg(test)]
mod tests {
    use super::Parenthesized;
    use diesel::dsl::sql;
    use diesel::sql_types::Bool;

    #[test]
    fn parenthesized_wraps_the_inner_sql() {
        let fragment = Parenthesized(sql::<Bool>("a OR b"));
        let rendered = diesel::debug_query::<crate::RuntimeBackend, _>(&fragment).to_string();
        assert!(rendered.starts_with("(a OR b)"), "{rendered}");
    }
}
