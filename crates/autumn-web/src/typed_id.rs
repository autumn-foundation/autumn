//! The shared shape of the framework's string id newtypes (ADR 0061).
//!
//! [`TenantId`](crate::tenancy::TenantId) set the pattern (ADR 0057): a
//! non-validating newtype over `String`, no `Deref`, `serde(transparent)`,
//! and a `Text` column. [`string_id!`] writes that pattern for the other ids,
//! so each one is a few lines and every id behaves the same.
//!
//! The macro is exported as the hidden `autumn_web::__string_id!` so the
//! workspace's extension crates (billing) give their ids the same shape. It
//! names every dependency through `autumn_web::__private`, so the calling
//! crate needs none of them, and the `Text` column impls follow autumn-web's
//! own `db` feature.

/// Declare a non-validating string id newtype.
///
/// The type gets `new`, `as_str`, `into_string`, `Display`, a `Debug` that
/// names the type, `FromStr` (infallible), `From` the string shapes and back
/// to `String` (owned or borrowed), `AsRef<str>`, `Borrow<str>`, `PartialEq`
/// with `str`, `&str` and `String` both ways, a transparent string serde
/// form, a string `OpenApiSchema` (with its inventory registration) and, when
/// autumn-web has `db`, `ToSql`/`FromSql<Text>` for every backend.
///
/// It does not derive `Default`: an empty id is a value a caller writes on
/// purpose, not a fallback.
///
/// This macro is semver-exempt. It is for the Autumn workspace's own crates.
///
/// ```
/// autumn_web::__string_id! {
///     /// An order's id.
///     pub struct OrderId;
/// }
///
/// let id = OrderId::new("ord_1");
/// assert_eq!(id, "ord_1");
/// assert_eq!(serde_json::to_string(&id).unwrap(), "\"ord_1\"");
/// ```
#[doc(hidden)]
#[macro_export]
macro_rules! __string_id {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident;
    ) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis struct $name(::std::string::String);

        impl $name {
            #[doc = concat!("Wrap a `", stringify!($name), "`.")]
            #[must_use]
            pub fn new(id: impl ::std::convert::Into<::std::string::String>) -> Self {
                Self(id.into())
            }

            /// The id as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Unwrap the id into its `String`.
            #[must_use]
            pub fn into_string(self) -> ::std::string::String {
                self.0
            }
        }

        impl ::std::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.debug_tuple(stringify!($name)).field(&self.0).finish()
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = ::std::convert::Infallible;

            fn from_str(s: &str) -> ::std::result::Result<Self, Self::Err> {
                ::std::result::Result::Ok(Self::new(s))
            }
        }

        impl ::std::convert::From<::std::string::String> for $name {
            fn from(id: ::std::string::String) -> Self {
                Self(id)
            }
        }

        impl ::std::convert::From<&str> for $name {
            fn from(id: &str) -> Self {
                Self(id.to_owned())
            }
        }

        impl ::std::convert::From<&::std::string::String> for $name {
            fn from(id: &::std::string::String) -> Self {
                Self(id.clone())
            }
        }

        impl ::std::convert::From<&$name> for $name {
            fn from(id: &$name) -> Self {
                id.clone()
            }
        }

        impl ::std::convert::From<$name> for ::std::string::String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl ::std::convert::From<&$name> for ::std::string::String {
            fn from(id: &$name) -> Self {
                id.0.clone()
            }
        }

        impl ::std::convert::AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        // `Hash`, `Eq` and `Ord` agree with `str`, so a map keyed by the id
        // reads with a `&str`.
        impl ::std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl ::std::cmp::PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl ::std::cmp::PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl ::std::cmp::PartialEq<::std::string::String> for $name {
            fn eq(&self, other: &::std::string::String) -> bool {
                self.0 == *other
            }
        }

        impl ::std::cmp::PartialEq<$name> for str {
            fn eq(&self, other: &$name) -> bool {
                self == other.0
            }
        }

        impl ::std::cmp::PartialEq<$name> for &str {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }

        impl ::std::cmp::PartialEq<$name> for ::std::string::String {
            fn eq(&self, other: &$name) -> bool {
                *self == other.0
            }
        }

        // The same wire form as `#[serde(transparent)]`, written out so the
        // calling crate needs no `serde` of its own.
        impl $crate::__private::serde::Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error>
            where
                S: $crate::__private::serde::Serializer,
            {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> $crate::__private::serde::Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> ::std::result::Result<Self, D::Error>
            where
                D: $crate::__private::serde::Deserializer<'de>,
            {
                <::std::string::String as $crate::__private::serde::Deserialize<'de>>::deserialize(
                    deserializer,
                )
                .map(Self)
            }
        }

        impl $crate::openapi::OpenApiSchema for $name {
            fn schema_name() -> &'static str {
                stringify!($name)
            }

            fn schema() -> $crate::__private::serde_json::Value {
                $crate::__private::serde_json::json!({ "type": "string" })
            }
        }

        // A `#[derive(OpenApiSchema)]` field of this type is a component
        // reference. The spec resolves it through this registration, so the
        // field is a string.
        $crate::__private::inventory::submit! {
            $crate::openapi::DerivedSchemaDescriptor {
                name: stringify!($name),
                identity: $crate::openapi::type_name_of::<$name>,
                schema: <$name as $crate::openapi::OpenApiSchema>::schema,
            }
        }

        $crate::__string_id_text_column!($name);
    };
}

/// The Diesel `Text` impls of a [`__string_id!`] type: the impls
/// `#[derive(AsExpression, FromSqlRow)]` writes, plus `ToSql`/`FromSql` that
/// forward to `String`. Empty when autumn-web has no `db`.
#[cfg(feature = "db")]
#[doc(hidden)]
#[macro_export]
macro_rules! __string_id_text_column {
    ($name:ident) => {
        const _: () = {
            use $crate::__private::diesel::internal::derives::as_expression::Bound;
            use $crate::__private::diesel::sql_types::{Nullable, Text};

            impl<'expr> $crate::__private::diesel::expression::AsExpression<Text> for &'expr $name {
                type Expression = Bound<Text, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl<'expr> $crate::__private::diesel::expression::AsExpression<Nullable<Text>>
                for &'expr $name
            {
                type Expression = Bound<Nullable<Text>, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl<'expr2, 'expr> $crate::__private::diesel::expression::AsExpression<Text>
                for &'expr2 &'expr $name
            {
                type Expression = Bound<Text, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl<'expr2, 'expr> $crate::__private::diesel::expression::AsExpression<Nullable<Text>>
                for &'expr2 &'expr $name
            {
                type Expression = Bound<Nullable<Text>, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl $crate::__private::diesel::expression::AsExpression<Text> for $name {
                type Expression = Bound<Text, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl $crate::__private::diesel::expression::AsExpression<Nullable<Text>> for $name {
                type Expression = Bound<Nullable<Text>, Self>;

                fn as_expression(self) -> Self::Expression {
                    Bound::new(self)
                }
            }

            impl<DB> $crate::__private::diesel::serialize::ToSql<Nullable<Text>, DB> for $name
            where
                DB: $crate::__private::diesel::backend::Backend,
                Self: $crate::__private::diesel::serialize::ToSql<Text, DB>,
            {
                fn to_sql<'b>(
                    &'b self,
                    out: &mut $crate::__private::diesel::serialize::Output<'b, '_, DB>,
                ) -> $crate::__private::diesel::serialize::Result {
                    $crate::__private::diesel::serialize::ToSql::<Text, DB>::to_sql(self, out)
                }
            }

            impl<DB> $crate::__private::diesel::serialize::ToSql<Text, DB> for $name
            where
                DB: $crate::__private::diesel::backend::Backend,
                ::std::string::String: $crate::__private::diesel::serialize::ToSql<Text, DB>,
            {
                fn to_sql<'b>(
                    &'b self,
                    out: &mut $crate::__private::diesel::serialize::Output<'b, '_, DB>,
                ) -> $crate::__private::diesel::serialize::Result {
                    <::std::string::String as $crate::__private::diesel::serialize::ToSql<
                        Text,
                        DB,
                    >>::to_sql(&self.0, out)
                }
            }

            impl<DB> $crate::__private::diesel::deserialize::FromSql<Text, DB> for $name
            where
                DB: $crate::__private::diesel::backend::Backend,
                ::std::string::String: $crate::__private::diesel::deserialize::FromSql<Text, DB>,
            {
                fn from_sql(
                    bytes: DB::RawValue<'_>,
                ) -> $crate::__private::diesel::deserialize::Result<Self> {
                    <::std::string::String as $crate::__private::diesel::deserialize::FromSql<
                        Text,
                        DB,
                    >>::from_sql(bytes)
                    .map($name)
                }
            }

            impl<DB, ST> $crate::__private::diesel::deserialize::Queryable<ST, DB> for $name
            where
                DB: $crate::__private::diesel::backend::Backend,
                ST: $crate::__private::diesel::sql_types::SingleValue,
                Self: $crate::__private::diesel::deserialize::FromSql<ST, DB>,
            {
                type Row = Self;

                fn build(row: Self) -> $crate::__private::diesel::deserialize::Result<Self> {
                    ::std::result::Result::Ok(row)
                }
            }
        };
    };
}

/// Without `db` a string id has no column impls.
#[cfg(not(feature = "db"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __string_id_text_column {
    ($name:ident) => {};
}

pub(crate) use crate::__string_id as string_id;

#[cfg(test)]
mod tests {
    crate::__string_id! {
        /// A test id.
        pub struct ThingId;
    }

    #[test]
    fn an_id_reads_as_its_string() {
        let id = ThingId::new("t-1");
        assert_eq!(AsRef::<str>::as_ref(&id), "t-1");
        assert_eq!(id.as_str(), "t-1");
        assert_eq!(String::from(&id), "t-1");
        assert_eq!(id.into_string(), "t-1");
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod sqlite_tests {
    //! The column impls are written out instead of derived, so drive each
    //! one through a real query: bind by value, by reference, by double
    //! reference and as a nullable column, then load the id back.

    use diesel::prelude::*;

    crate::__string_id! {
        /// A test id.
        pub struct ThingId;
    }

    diesel::table! {
        things (id) {
            id -> Text,
            parent -> Nullable<Text>,
        }
    }

    #[derive(Queryable, Insertable, Debug, PartialEq)]
    #[diesel(table_name = things)]
    struct Thing {
        id: ThingId,
        parent: Option<ThingId>,
    }

    fn connection() -> SqliteConnection {
        let mut conn = SqliteConnection::establish(":memory:").expect("open");
        diesel::sql_query("CREATE TABLE things (id TEXT PRIMARY KEY, parent TEXT)")
            .execute(&mut conn)
            .expect("create");
        conn
    }

    #[test]
    fn an_id_binds_and_loads_as_a_text_column() {
        let mut conn = connection();
        let root = ThingId::new("root");
        let child = Thing {
            id: ThingId::new("child"),
            parent: Some(root.clone()),
        };
        diesel::insert_into(things::table)
            .values((things::id.eq(&root), things::parent.eq(None::<ThingId>)))
            .execute(&mut conn)
            .expect("insert by reference");
        diesel::insert_into(things::table)
            .values(&child)
            .execute(&mut conn)
            .expect("insert a row");

        let loaded: Thing = things::table.find(&root).first(&mut conn).expect("find");
        assert_eq!(loaded.id, root);
        assert_eq!(loaded.parent, None);

        let by_parent: Vec<ThingId> = things::table
            .filter(things::parent.eq(&root))
            .select(things::id)
            .load(&mut conn)
            .expect("filter on a nullable column");
        assert_eq!(by_parent, [ThingId::new("child")]);

        let by_value: Thing = things::table
            .filter(things::id.eq(ThingId::new("child")))
            .first(&mut conn)
            .expect("bind by value");
        assert_eq!(by_value, child);

        let double = &&root;
        let count: i64 = things::table
            .filter(things::id.eq(double))
            .count()
            .get_result(&mut conn)
            .expect("bind by double reference");
        assert_eq!(count, 1);
    }
}
