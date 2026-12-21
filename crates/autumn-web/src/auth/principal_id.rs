//! [`PrincipalId`]: whoever a request acts as (ADR 0061).

use super::UserId;

crate::typed_id::string_id! {
    /// The id of a principal: a user, a service or the system.
    ///
    /// An API token authenticates a principal (`user:42`, `service:ci`), and
    /// audit records name one. The type does not validate it. A
    /// [`UserId`] converts into a `PrincipalId`. The reverse does not hold: a
    /// service principal is never a user.
    ///
    /// ```
    /// use autumn_web::auth::{PrincipalId, UserId};
    ///
    /// let service = PrincipalId::new("service:ci");
    /// assert_eq!(service, "service:ci");
    /// let user: PrincipalId = UserId::new("42").into();
    /// assert_eq!(user.as_str(), "42");
    /// ```
    pub struct PrincipalId;
}

impl From<UserId> for PrincipalId {
    fn from(user: UserId) -> Self {
        Self::new(user.into_string())
    }
}

impl From<&UserId> for PrincipalId {
    fn from(user: &UserId) -> Self {
        Self::new(user.as_str())
    }
}

/// A static empty principal, for the `Default` of a struct that borrows one.
pub(crate) fn empty() -> &'static PrincipalId {
    static EMPTY: PrincipalId = PrincipalId(String::new());
    &EMPTY
}

#[cfg(test)]
mod tests {
    use super::{PrincipalId, UserId};

    #[test]
    fn serde_is_a_plain_string() {
        let principal = PrincipalId::new("service:ci");
        assert_eq!(serde_json::to_string(&principal).unwrap(), "\"service:ci\"");
        let back: PrincipalId = serde_json::from_str("\"service:ci\"").unwrap();
        assert_eq!(back, principal);
    }

    #[test]
    fn a_user_id_converts_with_the_same_bytes() {
        let user = UserId::new("42");
        assert_eq!(PrincipalId::from(&user), "42");
        assert_eq!(PrincipalId::from(user), "42");
    }

    #[test]
    fn debug_names_the_type() {
        assert_eq!(format!("{:?}", PrincipalId::new("p")), "PrincipalId(\"p\")");
    }

    #[test]
    fn openapi_schema_is_a_string() {
        use crate::openapi::OpenApiSchema;
        assert_eq!(PrincipalId::schema_name(), "PrincipalId");
        assert_eq!(
            PrincipalId::schema(),
            serde_json::json!({ "type": "string" })
        );
    }
}
