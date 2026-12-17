//! Secret digest types for credential columns.
//!
//! [`PasswordDigest`] holds a bcrypt digest. [`TokenDigest`] holds the digest
//! of a reset, confirm, session, remember or magic-link token.
//!
//! These types do not implement `Serialize`, `Display`, `AsRef<str>` or
//! `Deref`. Their `Debug` prints `<redacted>`. Thus `Json(user)` or
//! `tracing::info!(?user)` cannot leak a digest. A `#[model]` field of one of
//! these types must be `#[private]`, else the build fails.
//!
//! To read the value on purpose, call `expose_secret()`.
//!
//! Both types map a `Text` column on Postgres and `SQLite`.

use std::fmt;

use serde::Deserialize;

macro_rules! secret_digest {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Default, Deserialize)]
        #[serde(transparent)]
        #[cfg_attr(feature = "db", derive(diesel::AsExpression, diesel::FromSqlRow))]
        #[cfg_attr(feature = "db", diesel(sql_type = diesel::sql_types::Text))]
        pub struct $name(String);

        impl $name {
            /// Wrap a stored digest.
            #[must_use]
            pub fn new(digest: impl Into<String>) -> Self {
                Self(digest.into())
            }

            /// The digest as text. Use this only to write it somewhere on
            /// purpose, for example an export. Do not log it or send it to
            /// a client.
            #[must_use]
            pub fn expose_secret(&self) -> &str {
                &self.0
            }

            /// The digest as an owned `String`. The same rules as
            /// [`Self::expose_secret`] apply.
            #[must_use]
            pub fn into_secret(self) -> String {
                self.0
            }
        }

        impl From<String> for $name {
            fn from(digest: String) -> Self {
                Self(digest)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }

        /// Constant-time compare, so the time does not show how many bytes match.
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                super::constant_time_eq(self.0.as_bytes(), other.0.as_bytes())
            }
        }

        impl Eq for $name {}

        impl crate::openapi::OpenApiSchema for $name {
            fn schema_name() -> &'static str {
                stringify!($name)
            }

            fn schema() -> serde_json::Value {
                serde_json::json!({ "type": "string", "format": "password", "writeOnly": true })
            }
        }

        // A derived schema refers to this type by name. The spec resolves the
        // name through this entry.
        inventory::submit! {
            crate::openapi::DerivedSchemaDescriptor {
                name: stringify!($name),
                identity: crate::openapi::type_name_of::<$name>,
                schema: <$name as crate::openapi::OpenApiSchema>::schema,
            }
        }
    };
}

secret_digest! {
    /// A bcrypt password digest.
    ///
    /// [`hash_password`](super::hash_password) returns one and
    /// [`verify_password`](super::verify_password) takes one.
    ///
    /// ```rust
    /// use autumn_web::auth::PasswordDigest;
    ///
    /// let digest = PasswordDigest::new("$2b$12$example");
    /// assert_eq!(format!("{digest:?}"), "PasswordDigest(<redacted>)");
    /// assert_eq!(digest.expose_secret(), "$2b$12$example");
    /// ```
    PasswordDigest
}

secret_digest! {
    /// The digest of a one-time or session token (reset, confirm, session,
    /// remember-me, magic link).
    ///
    /// ```rust
    /// use autumn_web::auth::TokenDigest;
    ///
    /// let digest = TokenDigest::new("9f86d081884c7d65");
    /// assert_eq!(format!("{digest:?}"), "TokenDigest(<redacted>)");
    /// ```
    TokenDigest
}

#[cfg(feature = "db")]
mod diesel_impls {
    use diesel::backend::Backend;
    use diesel::deserialize::{self, FromSql};
    use diesel::serialize::{self, Output, ToSql};
    use diesel::sql_types::Text;

    use super::{PasswordDigest, TokenDigest};

    macro_rules! text_column {
        ($name:ident) => {
            impl<DB> ToSql<Text, DB> for $name
            where
                DB: Backend,
                String: ToSql<Text, DB>,
            {
                fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, DB>) -> serialize::Result {
                    <String as ToSql<Text, DB>>::to_sql(&self.0, out)
                }
            }

            impl<DB> FromSql<Text, DB> for $name
            where
                DB: Backend,
                String: FromSql<Text, DB>,
            {
                fn from_sql(bytes: DB::RawValue<'_>) -> deserialize::Result<Self> {
                    <String as FromSql<Text, DB>>::from_sql(bytes).map(Self)
                }
            }
        };
    }

    text_column!(PasswordDigest);
    text_column!(TokenDigest);
}

#[cfg(test)]
mod tests {
    use super::{PasswordDigest, TokenDigest};

    #[test]
    fn debug_is_redacted() {
        assert_eq!(
            format!("{:?}", PasswordDigest::new("secret")),
            "PasswordDigest(<redacted>)"
        );
        assert_eq!(
            format!("{:#?}", TokenDigest::new("secret")),
            "TokenDigest(<redacted>)"
        );
    }

    #[test]
    fn equality_compares_the_whole_value() {
        assert_eq!(TokenDigest::new("abc"), TokenDigest::new("abc"));
        assert_ne!(TokenDigest::new("abc"), TokenDigest::new("abd"));
        assert_ne!(TokenDigest::new("abc"), TokenDigest::new("abcd"));
    }

    #[test]
    fn exposed_text_round_trips_through_deserialize() {
        let digest = TokenDigest::new("abc");
        let value = serde_json::Value::String(digest.expose_secret().to_owned());
        let back: Option<TokenDigest> = serde_json::from_value(value).unwrap();
        assert_eq!(back, Some(digest));
        let none: Option<TokenDigest> = serde_json::from_value(serde_json::Value::Null).unwrap();
        assert_eq!(none, None);
    }

    #[test]
    fn default_is_empty() {
        assert_eq!(PasswordDigest::default().expose_secret(), "");
    }

    #[test]
    fn openapi_schema_is_a_write_only_string() {
        use crate::openapi::OpenApiSchema as _;
        let schema = PasswordDigest::schema();
        assert_eq!(schema["type"], "string");
        assert_eq!(schema["writeOnly"], true);
    }
}
