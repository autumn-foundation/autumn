//! [`UserId`]: the typed id of an authenticated user (ADR 0061).

crate::typed_id::string_id! {
    /// The id of an authenticated user.
    ///
    /// The session stores it under the auth key (default `"user_id"`). The
    /// type does not validate it: an app may key users by a `BIGSERIAL`
    /// rendered as text, a UUID or an external subject. It is not a
    /// principal: an API token can name a service, which is never a user.
    ///
    /// ```
    /// use autumn_web::auth::UserId;
    ///
    /// let user = UserId::new("42");
    /// assert_eq!(user.as_str(), "42");
    /// assert_eq!(user, "42");
    /// assert_eq!(serde_json::to_string(&user).unwrap(), "\"42\"");
    /// ```
    pub struct UserId;
}

impl UserId {
    /// The user id held in `session` under `auth_key`, or `None` when the
    /// session has no user.
    pub async fn from_session(session: &crate::session::Session, auth_key: &str) -> Option<Self> {
        session.get(auth_key).await.map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::UserId;
    use std::collections::HashMap;

    #[test]
    fn serde_is_a_plain_string() {
        let user = UserId::new("42");
        assert_eq!(serde_json::to_string(&user).unwrap(), "\"42\"");
        let back: UserId = serde_json::from_str("\"42\"").unwrap();
        assert_eq!(back, user);
    }

    #[test]
    fn serde_refuses_a_non_string() {
        assert!(serde_json::from_str::<UserId>("42").is_err());
    }

    #[test]
    fn compares_with_str_and_string_both_ways() {
        let user = UserId::new("u1");
        assert_eq!(user, "u1");
        assert_eq!(user, *"u1");
        assert_eq!(user, "u1".to_owned());
        assert_eq!("u1", user);
        assert_eq!(*"u1", user);
        assert_eq!("u1".to_owned(), user);
        assert_ne!(user, "u2");
    }

    #[test]
    fn a_map_keyed_by_user_id_reads_by_str() {
        let mut map = HashMap::new();
        map.insert(UserId::new("u1"), 1);
        assert_eq!(map.get("u1"), Some(&1));
    }

    #[test]
    fn conversions_keep_the_bytes() {
        let owned = String::from("u1");
        assert_eq!(UserId::from(owned.clone()).as_str(), "u1");
        assert_eq!(UserId::from(&owned).as_str(), "u1");
        assert_eq!(UserId::from("u1").as_str(), "u1");
        assert_eq!("u1".parse::<UserId>().unwrap().as_str(), "u1");
        let user = UserId::new("u1");
        assert_eq!(UserId::from(&user), user);
        assert_eq!(String::from(user.clone()), "u1");
        assert_eq!(user.to_string(), "u1");
        assert_eq!(user.into_string(), "u1");
    }

    #[test]
    fn debug_names_the_type() {
        assert_eq!(format!("{:?}", UserId::new("u1")), "UserId(\"u1\")");
    }

    #[test]
    fn openapi_schema_is_a_string() {
        use crate::openapi::OpenApiSchema;
        assert_eq!(UserId::schema_name(), "UserId");
        assert_eq!(UserId::schema(), serde_json::json!({ "type": "string" }));
    }

    #[tokio::test]
    async fn from_session_reads_the_auth_key() {
        let data = HashMap::from([("uid".to_owned(), "7".to_owned())]);
        let session = crate::session::Session::new_for_test("sid".to_owned(), data);
        assert_eq!(
            UserId::from_session(&session, "uid").await,
            Some(UserId::new("7"))
        );
        assert_eq!(UserId::from_session(&session, "user_id").await, None);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn round_trips_through_a_sqlite_text_column() {
        use diesel::prelude::*;
        use diesel::sql_types::Text;

        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = Text)]
            user_id: UserId,
        }

        let mut conn = SqliteConnection::establish(":memory:").unwrap();
        let row: Row = diesel::sql_query("SELECT ? AS user_id")
            .bind::<Text, _>(UserId::new("u1"))
            .get_result(&mut conn)
            .unwrap();
        assert_eq!(row.user_id, "u1");
    }
}
