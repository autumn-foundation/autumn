//! The shared shape of the framework's string id newtypes (ADR 0061).
//!
//! [`TenantId`](crate::tenancy::TenantId) set the pattern (ADR 0057): a
//! non-validating newtype over `String`, no `Deref`, `serde(transparent)`,
//! and a `Text` column. [`string_id!`] writes that pattern for the other ids,
//! so each one is a few lines and every id behaves the same.

/// Declare a non-validating string id newtype.
///
/// The type gets `new`, `as_str`, `into_string`, `Display`, a `Debug` that
/// names the type, `FromStr` (infallible), `From` the string shapes and back
/// to `String` (owned or borrowed), `AsRef<str>`, `Borrow<str>`, `PartialEq` with `str`, `&str`
/// and `String` both ways, a string `OpenApiSchema` (with its inventory
/// registration) and, with `db`, `ToSql`/`FromSql<Text>` for every backend.
///
/// It does not derive `Default`: an empty id is a value a caller writes on
/// purpose, not a fallback.
macro_rules! string_id {
    (
        $(#[$meta:meta])*
        pub struct $name:ident;
    ) => {
        $(#[$meta])*
        #[derive(
            Clone,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            ::serde::Serialize,
            ::serde::Deserialize,
        )]
        #[cfg_attr(feature = "db", derive(::diesel::AsExpression, ::diesel::FromSqlRow))]
        #[cfg_attr(feature = "db", diesel(sql_type = ::diesel::sql_types::Text))]
        #[serde(transparent)]
        pub struct $name(::std::string::String);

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
                Ok(Self::new(s))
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

        impl $crate::openapi::OpenApiSchema for $name {
            fn schema_name() -> &'static str {
                stringify!($name)
            }

            fn schema() -> ::serde_json::Value {
                ::serde_json::json!({ "type": "string" })
            }
        }

        // A `#[derive(OpenApiSchema)]` field of this type is a component
        // reference. The spec resolves it through this registration, so the
        // field is a string.
        ::inventory::submit! {
            $crate::openapi::DerivedSchemaDescriptor {
                name: stringify!($name),
                identity: $crate::openapi::type_name_of::<$name>,
                schema: <$name as $crate::openapi::OpenApiSchema>::schema,
            }
        }

        #[cfg(feature = "db")]
        impl<DB> ::diesel::serialize::ToSql<::diesel::sql_types::Text, DB> for $name
        where
            DB: ::diesel::backend::Backend,
            ::std::string::String: ::diesel::serialize::ToSql<::diesel::sql_types::Text, DB>,
        {
            fn to_sql<'b>(
                &'b self,
                out: &mut ::diesel::serialize::Output<'b, '_, DB>,
            ) -> ::diesel::serialize::Result {
                <::std::string::String as ::diesel::serialize::ToSql<
                    ::diesel::sql_types::Text,
                    DB,
                >>::to_sql(&self.0, out)
            }
        }

        #[cfg(feature = "db")]
        impl<DB> ::diesel::deserialize::FromSql<::diesel::sql_types::Text, DB> for $name
        where
            DB: ::diesel::backend::Backend,
            ::std::string::String: ::diesel::deserialize::FromSql<::diesel::sql_types::Text, DB>,
        {
            fn from_sql(bytes: DB::RawValue<'_>) -> ::diesel::deserialize::Result<Self> {
                <::std::string::String as ::diesel::deserialize::FromSql<
                    ::diesel::sql_types::Text,
                    DB,
                >>::from_sql(bytes)
                .map(Self)
            }
        }
    };
}

pub(crate) use string_id;
