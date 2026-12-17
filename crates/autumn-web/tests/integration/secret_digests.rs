//! Secret digest types and redacted token `Debug` output.
//!
//! A `#[model]` with `#[private]` digest columns must keep the digests out of
//! JSON and out of `Debug`, and must still read and write them through Diesel.
//!
//! Sync Diesel imports stay inside each function. The sync `RunQueryDsl` must
//! not be in scope where `#[model]` expands its async query code.

#![cfg(feature = "db")]

use autumn_web::auth::{
    ApiToken, PasswordDigest, RememberCredential, RememberRecord, TokenDigest, hash_password,
    verify_password,
};

const PASSWORD_SECRET: &str = "$2b$12$abcdefghijklmnopqrstuuSECRETSECRETSECRETSECRETSECRETS";
const TOKEN_SECRET: &str = "f00dfacecafebeefdeadbeefsecret";

diesel::table! {
    digest_users (id) {
        id -> Integer,
        email -> Text,
        password_digest -> Text,
        reset_token_digest -> Nullable<Text>,
        totp_secret_encrypted -> Nullable<Text>,
    }
}

#[autumn_web::model(table = "digest_users")]
pub struct DigestUser {
    pub id: i32,
    pub email: String,
    #[private]
    pub password_digest: PasswordDigest,
    #[private]
    pub reset_token_digest: Option<TokenDigest>,
    #[private]
    pub totp_secret_encrypted: Option<String>,
}

diesel::table! {
    skip_digest_users (id) {
        id -> Integer,
        password_digest -> Text,
    }
}

/// `#[serde(skip)]` is also accepted in place of `#[private]`.
#[autumn_web::model(table = "skip_digest_users")]
pub struct SkipDigestUser {
    pub id: i32,
    #[serde(skip)]
    pub password_digest: PasswordDigest,
}

fn sample_user() -> DigestUser {
    DigestUser {
        id: 1,
        email: "a@example.com".to_owned(),
        password_digest: PasswordDigest::new(PASSWORD_SECRET),
        reset_token_digest: Some(TokenDigest::new(TOKEN_SECRET)),
        totp_secret_encrypted: Some("ciphertext-secret".to_owned()),
    }
}

#[test]
fn debug_of_digest_types_hides_the_secret() {
    let password = PasswordDigest::new(PASSWORD_SECRET);
    let token = TokenDigest::new(TOKEN_SECRET);
    let password_debug = format!("{password:?}");
    let token_debug = format!("{token:?}");
    assert_eq!(password_debug, "PasswordDigest(<redacted>)");
    assert_eq!(token_debug, "TokenDigest(<redacted>)");
    assert!(!format!("{:?}", Some(&token)).contains(TOKEN_SECRET));
}

#[test]
fn expose_secret_is_the_named_opt_out() {
    assert_eq!(
        PasswordDigest::new(PASSWORD_SECRET).expose_secret(),
        PASSWORD_SECRET
    );
    assert_eq!(TokenDigest::new(TOKEN_SECRET).expose_secret(), TOKEN_SECRET);
    assert_eq!(
        TokenDigest::from(TOKEN_SECRET.to_owned()).into_secret(),
        TOKEN_SECRET
    );
}

#[test]
fn digest_types_deserialize_from_a_json_string() {
    let digest: PasswordDigest = serde_json::from_str(&format!("\"{PASSWORD_SECRET}\"")).unwrap();
    assert_eq!(digest, PasswordDigest::new(PASSWORD_SECRET));
    let token: TokenDigest = serde_json::from_str(&format!("\"{TOKEN_SECRET}\"")).unwrap();
    assert_ne!(token, TokenDigest::new("other"));
}

#[test]
fn default_digest_is_empty_and_never_verifies() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ok = rt
        .block_on(verify_password("", &PasswordDigest::default()))
        .unwrap();
    assert!(!ok);
}

#[test]
fn hash_password_returns_a_digest_that_verifies() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let digest: PasswordDigest = hash_password("correct horse").await.unwrap();
        assert!(digest.expose_secret().starts_with("$2b$"));
        assert!(verify_password("correct horse", &digest).await.unwrap());
        assert!(!verify_password("wrong", &digest).await.unwrap());
        assert!(!format!("{digest:?}").contains(digest.expose_secret()));
    });
}

#[test]
fn private_digest_columns_are_absent_from_model_json() {
    let json = serde_json::to_value(sample_user()).unwrap();
    let object = json.as_object().unwrap();
    for key in [
        "password_digest",
        "reset_token_digest",
        "totp_secret_encrypted",
    ] {
        assert!(
            !object.contains_key(key),
            "`{key}` leaked into JSON: {json}"
        );
    }
    assert_eq!(object["email"], "a@example.com");
}

#[test]
fn private_columns_are_redacted_in_model_debug() {
    let debug = format!("{:?}", sample_user());
    for secret in [PASSWORD_SECRET, TOKEN_SECRET, "ciphertext-secret"] {
        assert!(!debug.contains(secret), "secret leaked into Debug: {debug}");
    }
    assert!(debug.contains("a@example.com"), "{debug}");
}

#[test]
fn write_structs_skip_digest_columns_when_serialized() {
    let new = NewDigestUser {
        email: "a@example.com".to_owned(),
        password_digest: PasswordDigest::new(PASSWORD_SECRET),
        reset_token_digest: None,
        totp_secret_encrypted: None,
    };
    let json = serde_json::to_string(&new).unwrap();
    assert!(!json.contains("password_digest"), "{json}");
    assert!(!format!("{new:?}").contains(PASSWORD_SECRET));

    let update = UpdateDigestUser {
        password_digest: autumn_web::hooks::Patch::Set(PasswordDigest::new(PASSWORD_SECRET)),
        ..UpdateDigestUser::default()
    };
    let json = serde_json::to_string(&update).unwrap();
    assert!(!json.contains(PASSWORD_SECRET), "{json}");
}

#[test]
fn digest_columns_round_trip_through_sqlite() {
    use diesel::connection::SimpleConnection;
    use diesel::prelude::*;

    let mut conn = SqliteConnection::establish(":memory:").unwrap();
    conn.batch_execute(
        "CREATE TABLE digest_users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, \
         password_digest TEXT NOT NULL, reset_token_digest TEXT NULL, \
         totp_secret_encrypted TEXT NULL)",
    )
    .unwrap();

    diesel::insert_into(digest_users::table)
        .values(NewDigestUser {
            email: "a@example.com".to_owned(),
            password_digest: PasswordDigest::new(PASSWORD_SECRET),
            reset_token_digest: Some(TokenDigest::new(TOKEN_SECRET)),
            totp_secret_encrypted: None,
        })
        .execute(&mut conn)
        .unwrap();

    let stored: (String, Option<String>) = digest_users::table
        .select((
            digest_users::password_digest,
            digest_users::reset_token_digest,
        ))
        .first(&mut conn)
        .unwrap();
    assert_eq!(stored.0, PASSWORD_SECRET);
    assert_eq!(stored.1.as_deref(), Some(TOKEN_SECRET));

    let found: DigestUser = digest_users::table
        .filter(digest_users::reset_token_digest.eq(Some(TokenDigest::new(TOKEN_SECRET))))
        .select(DigestUser::as_select())
        .first(&mut conn)
        .unwrap();
    assert_eq!(found.password_digest, PasswordDigest::new(PASSWORD_SECRET));
    assert_eq!(
        found.reset_token_digest,
        Some(TokenDigest::new(TOKEN_SECRET))
    );
}

#[test]
fn api_token_debug_hides_the_value() {
    let token = ApiToken("user:42-secret-principal".to_owned());
    let debug = format!("{token:?}");
    assert!(!debug.contains("user:42-secret-principal"), "{debug}");
    assert_eq!(debug, "ApiToken(<redacted>)");
}

#[test]
fn remember_types_debug_hides_tokens_and_hashes() {
    let credential = RememberCredential {
        series: "series-id".to_owned(),
        token: "raw-remember-token-secret".to_owned(),
    };
    let debug = format!("{credential:?}");
    assert!(!debug.contains("raw-remember-token-secret"), "{debug}");
    assert!(debug.contains("series-id"), "{debug}");

    let record = RememberRecord {
        series: "series-id".to_owned(),
        token_hash: "current-hash-secret".to_owned(),
        previous_token_hash: Some("previous-hash-secret".to_owned()),
        rotated_at: None,
        expires_at: autumn_web::time::Timestamp::UNIX_EPOCH,
    };
    let debug = format!("{record:?}");
    assert!(!debug.contains("current-hash-secret"), "{debug}");
    assert!(!debug.contains("previous-hash-secret"), "{debug}");
}

#[test]
fn csrf_token_debug_hides_the_value() {
    let token = autumn_web::security::CsrfToken::new("csrf-secret-value".to_owned());
    let debug = format!("{token:?}");
    assert!(!debug.contains("csrf-secret-value"), "{debug}");
    assert_eq!(token.token(), "csrf-secret-value");
}

#[test]
fn serde_skipped_digest_is_absent_from_json_and_write_structs() {
    let user = SkipDigestUser {
        id: 1,
        password_digest: PasswordDigest::new(PASSWORD_SECRET),
    };
    let json = serde_json::to_string(&user).unwrap();
    assert!(!json.contains(PASSWORD_SECRET), "{json}");

    let new_user = NewSkipDigestUser {
        password_digest: PasswordDigest::new(PASSWORD_SECRET),
    };
    let json = serde_json::to_string(&new_user).unwrap();
    assert!(!json.contains(PASSWORD_SECRET), "{json}");
}

#[test]
fn commit_hook_journal_round_trips_digest_columns() {
    let user = sample_user();
    let value = user.__autumn_commit_hook_to_value().unwrap();
    assert_eq!(value["password_digest"], PASSWORD_SECRET);
    assert_eq!(value["reset_token_digest"], TOKEN_SECRET);

    let back = DigestUser::__autumn_commit_hook_from_value(value).unwrap();
    assert_eq!(back.password_digest, user.password_digest);
    assert_eq!(back.reset_token_digest, user.reset_token_digest);

    let mut cleared = sample_user();
    cleared.reset_token_digest = None;
    let value = cleared.__autumn_commit_hook_to_value().unwrap();
    assert!(value["reset_token_digest"].is_null());
    let back = DigestUser::__autumn_commit_hook_from_value(value).unwrap();
    assert_eq!(back.reset_token_digest, None);
}
