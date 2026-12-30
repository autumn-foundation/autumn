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

/// The position after a row of a `cursor_page` on `SQLite`: the sort key as the
/// database stores it, and the id.
///
/// `SQLite` compares stored values, and one key can have more than one stored
/// form. `CURRENT_TIMESTAMP` writes `2026-12-27 07:14:49`, and a bound
/// `Timestamp` is `2026-12-27 07:14:49+00:00`. A cursor that binds the decoded
/// key is then not equal to the row it came from, and the next page returns
/// that row again. The stored value is always equal to itself.
///
/// Framework plumbing for `#[repository(cursor_key_type = ...)]`.
#[cfg(feature = "sqlite")]
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StoredCursor {
    /// The stored sort key.
    pub key: StoredKey,
    /// The id, which orders rows with an equal key.
    pub id: i64,
}

/// A `SQLite` value in its storage class. It reads from a column of any SQL
/// type, and binds back as the same value.
///
/// See [`StoredCursor`].
#[cfg(feature = "sqlite")]
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, diesel::FromSqlRow)]
#[serde(rename_all = "snake_case")]
pub enum StoredKey {
    /// `NULL`. No row sorts after it, so the walk stops there.
    Null,
    /// `INTEGER`.
    Integer(i64),
    /// `REAL`. The token holds the bits, because JSON text can round a float.
    Real(#[serde(with = "stored::float_bits")] f64),
    /// `TEXT`.
    Text(String),
    /// `BLOB`.
    Blob(Vec<u8>),
}

#[cfg(feature = "sqlite")]
mod stored {
    use std::marker::PhantomData;

    use super::StoredKey;
    use diesel::deserialize::{self, FromSql};
    use diesel::expression::{
        AppearsOnTable, AsExpression, Expression, TypedExpressionType, ValidGrouping, is_aggregate,
    };
    use diesel::query_builder::{AstPass, QueryFragment, QueryId};
    use diesel::result::QueryResult;
    use diesel::sql_types::{BigInt, Binary, Double, Nullable, SqlType, Text};
    use diesel::sqlite::{Sqlite, SqliteType, SqliteValue};

    impl<ST> FromSql<ST, Sqlite> for StoredKey {
        fn from_sql(mut value: SqliteValue<'_, '_, '_>) -> deserialize::Result<Self> {
            Ok(match value.value_type() {
                None => Self::Null,
                Some(SqliteType::Integer | SqliteType::SmallInt | SqliteType::Long) => {
                    Self::Integer(value.read_long())
                }
                Some(SqliteType::Float | SqliteType::Double) => Self::Real(value.read_double()),
                Some(SqliteType::Text) => Self::Text(value.read_text().to_owned()),
                Some(SqliteType::Binary) => Self::Blob(value.read_blob().to_vec()),
            })
        }

        fn from_nullable_sql(value: Option<SqliteValue<'_, '_, '_>>) -> deserialize::Result<Self> {
            value.map_or(Ok(Self::Null), <Self as FromSql<ST, Sqlite>>::from_sql)
        }
    }

    impl<ST> AsExpression<ST> for StoredKey
    where
        ST: SqlType + TypedExpressionType,
    {
        type Expression = StoredKeyBind<ST>;

        fn as_expression(self) -> Self::Expression {
            StoredKeyBind {
                key: self,
                sql_type: PhantomData,
            }
        }
    }

    /// A [`StoredKey`] where a query expects a value of type `ST`.
    ///
    /// It binds with the type of the stored value and not with `ST`. Diesel
    /// refuses a bind whose value and type differ, such as the text of a date
    /// for an integer type, or an `i64` for a 32-bit column.
    #[derive(Debug, Clone)]
    pub struct StoredKeyBind<ST> {
        key: StoredKey,
        sql_type: PhantomData<fn() -> ST>,
    }

    impl<ST> Expression for StoredKeyBind<ST>
    where
        ST: SqlType + TypedExpressionType,
    {
        type SqlType = ST;
    }

    impl<ST> QueryFragment<Sqlite> for StoredKeyBind<ST> {
        fn walk_ast<'b>(&'b self, mut out: AstPass<'_, 'b, Sqlite>) -> QueryResult<()> {
            match &self.key {
                StoredKey::Null => out.push_bind_param::<Nullable<Text>, Option<String>>(&None),
                StoredKey::Integer(value) => out.push_bind_param::<BigInt, _>(value),
                StoredKey::Real(value) => out.push_bind_param::<Double, _>(value),
                StoredKey::Text(value) => out.push_bind_param::<Text, _>(value),
                StoredKey::Blob(value) => out.push_bind_param::<Binary, _>(value),
            }
        }
    }

    impl<ST> QueryId for StoredKeyBind<ST> {
        type QueryId = ();
        // The type does not say which bind the value takes.
        const HAS_STATIC_QUERY_ID: bool = false;
    }

    impl<ST, GB> ValidGrouping<GB> for StoredKeyBind<ST> {
        type IsAggregate = is_aggregate::Never;
    }

    impl<ST, QS> AppearsOnTable<QS> for StoredKeyBind<ST> where Self: Expression {}

    /// An `f64` as its bits.
    pub(super) mod float_bits {
        use serde::{Deserialize as _, Deserializer, Serializer};

        #[allow(
            clippy::trivially_copy_pass_by_ref,
            reason = "serde gives the field by reference"
        )]
        pub fn serialize<S: Serializer>(value: &f64, out: S) -> Result<S::Ok, S::Error> {
            out.serialize_u64(value.to_bits())
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
            u64::deserialize(input).map(f64::from_bits)
        }
    }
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

    /// Each storage class reads, crosses a cursor token and binds as itself.
    #[cfg(feature = "sqlite")]
    #[test]
    fn a_stored_key_binds_as_the_value_it_was_read_from() {
        use super::{StoredCursor, StoredKey};
        use crate::pagination::Cursor;
        use diesel::sql_types::{Bool, Integer, Nullable, Text};

        let mut conn = diesel::SqliteConnection::establish(":memory:").expect("open");
        for (literal, expected) in [
            ("NULL", StoredKey::Null),
            (
                "9007199254740993",
                StoredKey::Integer(9_007_199_254_740_993),
            ),
            ("0.1", StoredKey::Real(0.1)),
            ("9e999", StoredKey::Real(f64::INFINITY)),
            (
                "'2026-12-27 07:14:49'",
                StoredKey::Text("2026-12-27 07:14:49".into()),
            ),
            ("x'00ff'", StoredKey::Blob(vec![0, 255])),
        ] {
            let read: StoredKey = diesel::select(diesel::dsl::sql::<Nullable<Text>>(literal))
                .get_result(&mut conn)
                .expect("read");
            assert_eq!(read, expected, "{literal}");

            let token = Cursor::encode(&StoredCursor { key: read, id: 7 }).expect("encode");
            let cursor: StoredCursor = Cursor::decode(&token).expect("decode");
            assert_eq!(
                cursor,
                StoredCursor {
                    key: expected,
                    id: 7
                }
            );

            // The type of the column does not change the bind.
            let is = format!("{literal} IS ");
            let same: (bool, bool) = diesel::select((
                diesel::dsl::sql::<Bool>(&is).bind::<Nullable<Text>, _>(cursor.key.clone()),
                diesel::dsl::sql::<Bool>(&is).bind::<Integer, _>(cursor.key),
            ))
            .get_result(&mut conn)
            .expect("compare");
            assert_eq!(same, (true, true), "{literal}");
        }
    }

    /// A cursor of an older release is `[key, id]`. It is not a
    /// [`StoredCursor`](super::StoredCursor), so `cursor_page` binds the key.
    #[cfg(feature = "sqlite")]
    #[test]
    fn a_typed_cursor_is_not_a_stored_cursor() {
        use crate::pagination::Cursor;
        let token = Cursor::encode(&(5, 9_i64)).expect("encode");
        assert_eq!(Cursor::decode::<super::StoredCursor>(&token), None);
        assert_eq!(Cursor::decode::<(i32, i64)>(&token), Some((5, 9)));
    }
}
