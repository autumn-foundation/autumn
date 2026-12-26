//! The keyset predicate of the generated `cursor_page`.

use diesel::backend::Backend;
use diesel::expression::{AppearsOnTable, AsExpression, Expression, ValidGrouping};
use diesel::query_builder::{AstPass, QueryFragment, QueryId};
use diesel::result::QueryResult;
use diesel::sql_types::{BigInt, Bool, SingleValue, SqlType};

/// The rows that sort after the cursor `(after_key, after_id)` in
/// `key DESC, id DESC` order: `(key, id) < (after_key, after_id)`.
///
/// The row comparison matters. An index on `(key, id)` serves it as a range
/// that starts at the cursor. The planner does not make a range of the equal
/// `key < k OR (key = k AND id < i)`: it filters each row from the start of
/// the index, so the cost of a page grows with its depth.
///
/// Framework plumbing for `#[repository(cursor_key = ...)]`.
#[doc(hidden)]
pub fn keyset_before<K, I, V>(
    key: K,
    id: I,
    after_key: V,
    after_id: i64,
) -> KeysetBefore<K, I, V::Expression, <i64 as AsExpression<BigInt>>::Expression>
where
    K: Expression,
    K::SqlType: SqlType + SingleValue,
    I: Expression<SqlType = BigInt>,
    V: AsExpression<K::SqlType>,
{
    KeysetBefore {
        key,
        id,
        after_key: after_key.as_expression(),
        after_id: <i64 as AsExpression<BigInt>>::as_expression(after_id),
    }
}

/// The expression [`keyset_before`] returns.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, QueryId, ValidGrouping)]
pub struct KeysetBefore<K, I, AK, AI> {
    key: K,
    id: I,
    after_key: AK,
    after_id: AI,
}

impl<K, I, AK, AI> Expression for KeysetBefore<K, I, AK, AI>
where
    K: Expression,
    I: Expression,
    AK: Expression,
    AI: Expression,
{
    type SqlType = Bool;
}

impl<K, I, AK, AI, DB> QueryFragment<DB> for KeysetBefore<K, I, AK, AI>
where
    K: QueryFragment<DB>,
    I: QueryFragment<DB>,
    AK: QueryFragment<DB>,
    AI: QueryFragment<DB>,
    DB: Backend,
{
    fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, DB>) -> QueryResult<()> {
        out.push_sql("(");
        self.key.walk_ast(out.reborrow())?;
        out.push_sql(", ");
        self.id.walk_ast(out.reborrow())?;
        out.push_sql(") < (");
        self.after_key.walk_ast(out.reborrow())?;
        out.push_sql(", ");
        self.after_id.walk_ast(out.reborrow())?;
        out.push_sql(")");
        Ok(())
    }
}

impl<K, I, AK, AI, QS> AppearsOnTable<QS> for KeysetBefore<K, I, AK, AI>
where
    K: AppearsOnTable<QS>,
    I: AppearsOnTable<QS>,
    AK: AppearsOnTable<QS>,
    AI: AppearsOnTable<QS>,
{
}

#[cfg(test)]
mod tests {
    use super::keyset_before;
    use diesel::prelude::*;

    diesel::table! {
        posts (id) {
            id -> Int8,
            likes -> Int4,
            draft -> Bool,
        }
    }

    #[test]
    fn the_cursor_is_one_row_comparison() {
        let query = posts::table
            .filter(posts::draft.eq(false))
            .filter(keyset_before(posts::likes, posts::id, 5, 9))
            .select(posts::id);
        let sql = diesel::debug_query::<crate::RuntimeBackend, _>(&query)
            .to_string()
            .replace(['"', '`'], "");
        let predicate = if cfg!(feature = "sqlite") {
            "(posts.likes, posts.id) < (?, ?)"
        } else {
            "(posts.likes, posts.id) < ($2, $3)"
        };
        assert!(sql.contains(predicate), "{sql}");
        assert!(sql.ends_with("binds: [false, 5, 9]"), "{sql}");
    }
}
