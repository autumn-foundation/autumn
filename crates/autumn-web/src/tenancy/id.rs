//! [`TenantId`]: the typed tenant identifier (ADR 0057).
//!
//! A tenant id is an opaque string. The type does not validate it: a header,
//! a subdomain, a session value and a JWT claim all resolve to a `TenantId`,
//! and a stored `tenant_id` column reads back as one, including the `""`
//! that framework tables use for "no tenant". A use that needs a stricter
//! shape parses it into a refinement, for example
//! [`TenantDbId`](crate::fleet_layout::TenantDbId) for a file name.

use std::borrow::Borrow;
use std::convert::Infallible;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The id of a tenant.
///
/// Serializes as a plain JSON string and maps to a `Text` column, so a model
/// field, a JSON body and a query string keep their wire shape when they
/// change from `String` to `TenantId`.
///
/// ```
/// use autumn_web::tenancy::TenantId;
///
/// let tenant = TenantId::new("acme");
/// assert_eq!(tenant.as_str(), "acme");
/// assert_eq!(tenant, "acme");
/// assert_eq!(serde_json::to_string(&tenant).unwrap(), "\"acme\"");
/// ```
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "db", derive(diesel::AsExpression, diesel::FromSqlRow))]
#[cfg_attr(feature = "db", diesel(sql_type = diesel::sql_types::Text))]
#[serde(transparent)]
pub struct TenantId(String);

impl TenantId {
    /// Wrap a tenant id.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The tenant of the current task, or `None` when no tenant is in scope.
    ///
    /// The tenancy middleware and [`with_tenant`](super::with_tenant) set the
    /// scope.
    #[must_use]
    pub fn current() -> Option<Self> {
        super::CURRENT_TENANT.try_with(Clone::clone).ok().flatten()
    }

    /// The id as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Unwrap the id into its `String`.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TenantId").field(&self.0).finish()
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for TenantId {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::new(s))
    }
}

impl From<String> for TenantId {
    fn from(id: String) -> Self {
        Self(id)
    }
}

impl From<&str> for TenantId {
    fn from(id: &str) -> Self {
        Self(id.to_owned())
    }
}

impl From<&String> for TenantId {
    fn from(id: &String) -> Self {
        Self(id.clone())
    }
}

impl From<&Self> for TenantId {
    fn from(id: &Self) -> Self {
        id.clone()
    }
}

impl From<TenantId> for String {
    fn from(id: TenantId) -> Self {
        id.0
    }
}

impl AsRef<str> for TenantId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

// `Hash` and `Eq` on `TenantId` agree with `str`, so a map keyed by
// `TenantId` can be read with a `&str`.
impl Borrow<str> for TenantId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq<str> for TenantId {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for TenantId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<String> for TenantId {
    fn eq(&self, other: &String) -> bool {
        &self.0 == other
    }
}

impl PartialEq<TenantId> for str {
    fn eq(&self, other: &TenantId) -> bool {
        self == other.0
    }
}

impl PartialEq<TenantId> for &str {
    fn eq(&self, other: &TenantId) -> bool {
        *self == other.0
    }
}

impl PartialEq<TenantId> for String {
    fn eq(&self, other: &TenantId) -> bool {
        *self == other.0
    }
}

impl crate::openapi::OpenApiSchema for TenantId {
    fn schema_name() -> &'static str {
        "TenantId"
    }

    fn schema() -> serde_json::Value {
        serde_json::json!({ "type": "string" })
    }
}

// A `#[derive(OpenApiSchema)]` field of this type is a component reference.
// The spec resolves it through this registration, so the field is a string.
inventory::submit! {
    crate::openapi::DerivedSchemaDescriptor {
        name: "TenantId",
        identity: crate::openapi::type_name_of::<TenantId>,
        schema: <TenantId as crate::openapi::OpenApiSchema>::schema,
    }
}

#[cfg(feature = "db")]
mod diesel_types {
    use diesel::backend::Backend;
    use diesel::deserialize::{self, FromSql};
    use diesel::serialize::{self, Output, ToSql};
    use diesel::sql_types::Text;

    use super::TenantId;

    impl<DB> ToSql<Text, DB> for TenantId
    where
        DB: Backend,
        String: ToSql<Text, DB>,
    {
        fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, DB>) -> serialize::Result {
            <String as ToSql<Text, DB>>::to_sql(&self.0, out)
        }
    }

    impl<DB> FromSql<Text, DB> for TenantId
    where
        DB: Backend,
        String: FromSql<Text, DB>,
    {
        fn from_sql(bytes: DB::RawValue<'_>) -> deserialize::Result<Self> {
            <String as FromSql<Text, DB>>::from_sql(bytes).map(Self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TenantId;
    use std::collections::HashMap;

    #[test]
    fn serde_is_a_plain_string() {
        let tenant = TenantId::new("acme");
        assert_eq!(serde_json::to_string(&tenant).unwrap(), "\"acme\"");
        let back: TenantId = serde_json::from_str("\"acme\"").unwrap();
        assert_eq!(back, tenant);
    }

    #[test]
    fn serde_refuses_a_non_string() {
        assert!(serde_json::from_str::<TenantId>("42").is_err());
        assert!(serde_json::from_str::<TenantId>("null").is_err());
    }

    #[test]
    fn the_empty_id_round_trips() {
        let empty = TenantId::default();
        assert_eq!(empty, "");
        let back: TenantId = serde_json::from_str("\"\"").unwrap();
        assert_eq!(back, empty);
    }

    #[test]
    fn compares_with_str_and_string_both_ways() {
        let tenant = TenantId::from("acme");
        assert_eq!(tenant, "acme");
        assert_eq!(tenant, *"acme");
        assert_eq!(tenant, "acme".to_owned());
        assert_eq!("acme", tenant);
        assert_eq!(*"acme", tenant);
        assert_eq!("acme".to_owned(), tenant);
        assert_ne!(tenant, "Acme");
    }

    #[test]
    fn a_map_keyed_by_tenant_id_reads_by_str() {
        let mut map = HashMap::new();
        map.insert(TenantId::new("acme"), 1);
        assert_eq!(map.get("acme"), Some(&1));
        assert_eq!(map.get("other"), None);
    }

    #[test]
    fn conversions_keep_the_bytes() {
        let raw = "t-\u{e9}l\u{e8}ve".to_owned();
        let tenant: TenantId = raw.parse().unwrap();
        assert_eq!(tenant.to_string(), raw);
        assert_eq!(String::from(tenant.clone()), raw);
        assert_eq!(tenant.clone().into_string(), raw);
        assert_eq!(TenantId::from(&raw), tenant);
        assert_eq!(TenantId::from(&tenant), tenant);
        assert_eq!(AsRef::<str>::as_ref(&tenant), raw);
    }

    #[test]
    fn display_tenant_id_reads_no_tenant_as_empty() {
        use super::super::DisplayTenantId;
        assert_eq!(TenantId::new("acme").tenant_id_str(), "acme");
        assert_eq!(Some(TenantId::new("acme")).tenant_id_str(), "acme");
        assert_eq!(None::<TenantId>.tenant_id_str(), "");
        assert_eq!(None::<String>.tenant_id_str(), "");
        assert_eq!(Some("acme".to_owned()).tenant_id_str(), "acme");
    }

    #[test]
    fn a_scoped_topic_names_the_tenant_or_nothing() {
        use super::super::scoped_topic;
        assert_eq!(
            scoped_topic(&TenantId::new("acme"), "posts"),
            "tenant:acme:posts"
        );
        assert_eq!(
            scoped_topic(&"acme".to_owned(), "posts"),
            "tenant:acme:posts"
        );
        assert_eq!(scoped_topic(&None::<TenantId>, "posts"), "posts");
        assert_eq!(scoped_topic(&String::new(), "posts"), "posts");
        // A tenant named `default` no longer shares the no-tenant topic.
        assert_ne!(
            scoped_topic(&TenantId::new("default"), "posts"),
            scoped_topic(&None::<TenantId>, "posts")
        );
    }

    #[test]
    fn openapi_schema_is_a_string() {
        use crate::openapi::OpenApiSchema;
        assert_eq!(TenantId::schema_name(), "TenantId");
        assert_eq!(TenantId::schema(), serde_json::json!({ "type": "string" }));
        let identity = crate::openapi::type_name_of::<TenantId>();
        assert_eq!(
            crate::openapi::registered_derived_schema(identity),
            Some(serde_json::json!({ "type": "string" }))
        );
    }

    #[test]
    fn debug_names_the_type() {
        assert_eq!(format!("{:?}", TenantId::new("acme")), "TenantId(\"acme\")");
    }

    #[tokio::test]
    async fn current_reads_the_task_scope() {
        assert_eq!(TenantId::current(), None);
        let seen = super::super::with_tenant("acme", async { TenantId::current() }).await;
        assert_eq!(seen, Some(TenantId::new("acme")));
        let none = super::super::CURRENT_TENANT
            .scope(None, async { TenantId::current() })
            .await;
        assert_eq!(none, None);
    }

    #[tokio::test]
    async fn the_task_local_holds_the_typed_id() {
        let held: Option<TenantId> = super::super::CURRENT_TENANT
            .scope(Some(TenantId::new("acme")), async {
                super::super::CURRENT_TENANT
                    .try_with(Clone::clone)
                    .ok()
                    .flatten()
            })
            .await;
        assert_eq!(held, Some(TenantId::new("acme")));
    }

    #[tokio::test]
    async fn generated_code_reads_the_tenant_as_a_string() {
        assert_eq!(crate::__private::current_tenant_string(), None);
        let seen =
            super::super::with_tenant("acme", async { crate::__private::current_tenant_string() })
                .await;
        assert_eq!(seen.as_deref(), Some("acme"));
        // An empty id stays `Some("")`, apart from no tenant.
        let empty =
            super::super::with_tenant("", async { crate::__private::current_tenant_string() })
                .await;
        assert_eq!(empty.as_deref(), Some(""));
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn round_trips_through_a_sqlite_text_column() {
        use diesel::prelude::*;
        use diesel::sql_types::Text;

        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = Text)]
            tenant_id: TenantId,
        }

        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        let row: Row = diesel::sql_query("SELECT ? AS tenant_id")
            .bind::<Text, _>(TenantId::new("acme"))
            .get_result(&mut conn)
            .unwrap();
        assert_eq!(row.tenant_id, "acme");
    }
}
