//! Migration SQL and model files for the generated auth tables.

use std::fmt::Write as _;

use crate::generate::schema_edit::unique_index_sql;

// ── Template rendering ────────────────────────────────────────────────────────

/// Backend-specific SQL fragments for the hand-written auth migration DDL
/// (issue #1927).
///
/// The auth generator scaffolds several tables (users, sessions, remember
/// tokens, recovery codes, magic-link tokens, OAuth identities, `WebAuthn`
/// credentials) via hand-written `CREATE TABLE` strings. This carries the small
/// set of column-type fragments that differ between backends so the Postgres
/// output stays byte-for-byte identical while a `SQLite` app gets valid DDL:
/// `INTEGER PRIMARY KEY AUTOINCREMENT` for auto-increment ids (`SQLite` has no
/// `BIGSERIAL`), plain `INTEGER` for `BIGINT`/`INT`, and ISO-8601 `TEXT`
/// timestamps defaulted to `CURRENT_TIMESTAMP` (`SQLite` has no dedicated
/// timestamp type nor `NOW()`). Portable pieces (`TEXT`, `REFERENCES`, `UNIQUE`,
/// `CREATE INDEX`) are shared and unchanged. Mirrors the dialect mapping the
/// backend-aware model/migration generators use
/// (`crate::generate::dsl::IdType::pk_sql_for` / `FieldKind::sqlite_sql_type`).
#[derive(Clone, Copy)]
pub(super) struct AuthDdl {
    /// Auto-increment primary-key column definition (the SQL after `id `).
    pub(super) pk: &'static str,
    /// A `BIGINT` foreign-key / integer column type.
    pub(super) big_int: &'static str,
    /// A nullable timestamp column type (used as `{ts} NULL`).
    pub(super) ts: &'static str,
    /// A `NOT NULL` timestamp column defaulted to the creation time.
    pub(super) ts_not_null_default_now: &'static str,
    /// A `BOOLEAN NOT NULL DEFAULT FALSE` column.
    bool_not_null_false: &'static str,
    /// A small-integer `NOT NULL DEFAULT 0` column (`failed_attempts`).
    int_not_null_zero: &'static str,
}

impl AuthDdl {
    pub(super) const fn for_backend(backend: autumn_web::config::DatabaseBackend) -> Self {
        match backend {
            autumn_web::config::DatabaseBackend::Postgres => Self {
                pk: "BIGSERIAL PRIMARY KEY",
                big_int: "BIGINT",
                ts: "TIMESTAMP",
                ts_not_null_default_now: "TIMESTAMP NOT NULL DEFAULT NOW()",
                bool_not_null_false: "BOOLEAN NOT NULL DEFAULT FALSE",
                int_not_null_zero: "INT NOT NULL DEFAULT 0",
            },
            autumn_web::config::DatabaseBackend::Sqlite => Self {
                pk: "INTEGER PRIMARY KEY AUTOINCREMENT",
                big_int: "INTEGER",
                ts: "TEXT",
                ts_not_null_default_now: "TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP",
                bool_not_null_false: "INTEGER NOT NULL DEFAULT 0",
                int_not_null_zero: "INTEGER NOT NULL DEFAULT 0",
            },
        }
    }
}

/// Name of the per-login session-tracking table (issue #819), derived from
/// the auth resource: `User` → `user_sessions`, `Account` → `account_sessions`.
pub(super) fn sessions_table_name(snake_name: &str) -> String {
    format!("{snake_name}_sessions")
}

/// Table backing persistent "remember-me" login chains (issue #1397).
pub(super) fn remember_table_name(snake_name: &str) -> String {
    format!("{snake_name}_remember_tokens")
}

/// DDL for the tracked-sessions table, in the app's own dialect.
///
/// Shared by the scaffolded migration and the generated session-management
/// guide (issue #1908) so a `SQLite` app is never handed Postgres-only
/// `BIGSERIAL` / `NOW()` DDL, and the two copies cannot drift.
pub(super) fn render_sessions_table_ddl(
    backend: autumn_web::config::DatabaseBackend,
    snake_name: &str,
    user_table: &str,
) -> String {
    let d = AuthDdl::for_backend(backend);
    let sess_table = sessions_table_name(snake_name);
    format!(
        "CREATE TABLE {sess_table} (\n\
         \x20   id {pk},\n\
         \x20   user_id {big_int} NOT NULL REFERENCES {user_table}(id) ON DELETE CASCADE,\n\
         \x20   token_digest TEXT NOT NULL UNIQUE,\n\
         \x20   ip TEXT NOT NULL DEFAULT '',\n\
         \x20   user_agent TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_family TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_os TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_device TEXT NOT NULL DEFAULT '',\n\
         \x20   label TEXT NULL,\n\
         \x20   last_seen_at {created_at},\n\
         \x20   created_at {created_at}\n\
         );\n\
         \n\
         CREATE INDEX {sess_table}_user_id_idx ON {sess_table} (user_id);\n",
        pk = d.pk,
        big_int = d.big_int,
        created_at = d.ts_not_null_default_now,
    )
}

#[allow(clippy::too_many_lines)]
pub(super) fn render_migration_up(
    backend: autumn_web::config::DatabaseBackend,
    snake_name: &str,
    table: &str,
    features: super::AuthFeatures,
) -> String {
    let super::AuthFeatures {
        totp,
        magic_link,
        roles,
        ..
    } = features;
    let role_column = if roles { "    role TEXT NULL,\n" } else { "" };
    let d = AuthDdl::for_backend(backend);
    // TOTP columns are inserted after password_digest so the column order
    // matches the generated model struct and `schema.rs` block.
    let totp_columns = if totp {
        format!(
            "\x20   totp_secret_encrypted TEXT NULL,\n\
             \x20   totp_enabled {bool_default_false},\n\
             \x20   totp_last_used_step {big_int} NULL,\n",
            bool_default_false = d.bool_not_null_false,
            big_int = d.big_int,
        )
    } else {
        String::new()
    };
    let mut out = format!(
        "CREATE TABLE {table} (\n\
         \x20   id {pk},\n\
         \x20   email TEXT NOT NULL,\n\
         \x20   time_zone TEXT NULL,\n\
         \x20   password_digest TEXT NOT NULL,\n\
         {totp_columns}\
         \x20   failed_attempts {int_zero},\n\
         \x20   locked_at {ts} NULL,\n\
         \x20   reset_token_digest TEXT NULL,\n\
         \x20   reset_token_expires_at {ts} NULL,\n\
         \x20   confirm_token_digest TEXT NULL,\n\
         \x20   confirm_token_expires_at {ts} NULL,\n\
         \x20   email_confirmed_at {ts} NULL,\n\
         \x20   pending_email TEXT NULL,\n\
         \x20   export_requested_at {ts} NULL,\n\
         \x20   delete_requested_at {ts} NULL,\n\
         \x20   delete_scheduled_at {ts} NULL,\n\
         {role_column}\
         \x20   created_at {created_at}\n\
         );\n",
        pk = d.pk,
        int_zero = d.int_not_null_zero,
        ts = d.ts,
        created_at = d.ts_not_null_default_now,
    );
    // `email` uniqueness uses the same index helper as `field:String:unique` (#1032).
    out.push_str(&unique_index_sql(table, "email", &[]));
    // The emailed links look an account up by one of these digests. The index is partial, so an
    // account with no open link adds no entry.
    for column in ["reset_token_digest", "confirm_token_digest"] {
        let _ = writeln!(
            out,
            "CREATE INDEX idx_{table}_{column} ON {table} ({column}) WHERE {column} IS NOT NULL;"
        );
    }
    if totp {
        let _ = write!(
            out,
            "\n\
             CREATE TABLE recovery_codes (\n\
             \x20   id {pk},\n\
             \x20   user_id {big_int} NOT NULL REFERENCES {table}(id) ON DELETE CASCADE,\n\
             \x20   code_digest TEXT NOT NULL,\n\
             \x20   used_at {ts} NULL,\n\
             \x20   created_at {created_at}\n\
             );\n\
             \n\
             CREATE INDEX recovery_codes_user_id_idx ON recovery_codes (user_id);\n",
            pk = d.pk,
            big_int = d.big_int,
            ts = d.ts,
            created_at = d.ts_not_null_default_now,
        );
    }
    // Active login sessions (#819), keyed by the SHA-256 digest of the session id so a database
    // leak cannot be replayed as a session cookie.
    let _ = write!(
        out,
        "\n{ddl}",
        ddl = render_sessions_table_ddl(backend, snake_name, table),
    );
    // Remember-me login chains (#1397), one row per device keyed by `series`. `token_hash` rotates
    // on every use, so replaying a rotated-out cookie is detected as theft. Only the hash of the
    // current token is stored.
    let rem_table = remember_table_name(snake_name);
    let _ = write!(
        out,
        "\n\
         CREATE TABLE {rem_table} (\n\
         \x20   id {pk},\n\
         \x20   series TEXT NOT NULL UNIQUE,\n\
         \x20   user_id {big_int} NOT NULL REFERENCES {table}(id) ON DELETE CASCADE,\n\
         \x20   token_hash TEXT NOT NULL,\n\
         \x20   previous_token_hash TEXT NULL,\n\
         \x20   rotated_at {ts} NULL,\n\
         \x20   expires_at {ts} NOT NULL,\n\
         \x20   ip TEXT NOT NULL DEFAULT '',\n\
         \x20   user_agent TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_family TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_os TEXT NOT NULL DEFAULT '',\n\
         \x20   ua_device TEXT NOT NULL DEFAULT '',\n\
         \x20   label TEXT NULL,\n\
         \x20   last_used_at {ts} NULL,\n\
         \x20   created_at {created_at}\n\
         );\n\
         \n\
         CREATE INDEX {rem_table}_user_id_idx ON {rem_table} (user_id);\n",
        pk = d.pk,
        big_int = d.big_int,
        ts = d.ts,
        created_at = d.ts_not_null_default_now,
    );
    // Magic-link tokens (#1328): only the SHA-256 digest is stored; the raw token is only in the
    // emailed link. `consumed_at` makes it single-use; `expires_at` enforces the TTL.
    if magic_link {
        let _ = write!(
            out,
            "\n\
             CREATE TABLE magic_link_tokens (\n\
             \x20   id {pk},\n\
             \x20   user_id {big_int} NOT NULL REFERENCES {table}(id) ON DELETE CASCADE,\n\
             \x20   token_digest TEXT NOT NULL UNIQUE,\n\
             \x20   expires_at {ts} NOT NULL,\n\
             \x20   consumed_at {ts} NULL,\n\
             \x20   created_at {created_at}\n\
             );\n\
             \n\
             CREATE INDEX magic_link_tokens_user_id_idx ON magic_link_tokens (user_id);\n",
            pk = d.pk,
            big_int = d.big_int,
            ts = d.ts,
            created_at = d.ts_not_null_default_now,
        );
    }
    out
}

pub(super) fn render_migration_down(
    snake_name: &str,
    table: &str,
    features: super::AuthFeatures,
) -> String {
    let super::AuthFeatures {
        totp, magic_link, ..
    } = features;
    // Drop the dependent tables first so the FK constraints are satisfied.
    let sess_table = sessions_table_name(snake_name);
    let rem_table = remember_table_name(snake_name);
    let magic_drop = if magic_link {
        "DROP TABLE magic_link_tokens;\n"
    } else {
        ""
    };
    if totp {
        format!(
            "{magic_drop}DROP TABLE {rem_table};\nDROP TABLE {sess_table};\nDROP TABLE recovery_codes;\nDROP TABLE {table};\n"
        )
    } else {
        format!(
            "{magic_drop}DROP TABLE {rem_table};\nDROP TABLE {sess_table};\nDROP TABLE {table};\n"
        )
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn render_model_file(
    pascal_name: &str,
    _snake_name: &str,
    table: &str,
    features: super::AuthFeatures,
) -> String {
    let super::AuthFeatures { totp, roles, .. } = features;
    let (role_field, role_test_field) = if roles {
        (
            "    // No form sets this: `#[default]` keeps it out of the insert type.\n    \
             #[default]\n    pub role: Option<String>,\n",
            "            role: None,\n",
        )
    } else {
        ("", "")
    };
    // TOTP fields follow the migration/schema order (after password_digest).
    // `totp_secret_encrypted` is AES-GCM ciphertext and `totp_last_used_step` is the replay guard.
    // All three are `#[default]`, so `NewUser` omits them and signup gets the DB defaults.
    let totp_fields = if totp {
        "    #[default]\n\
         \x20   #[private]\n\
         \x20   pub totp_secret_encrypted: Option<String>,\n\
         \x20   #[default]\n\
         \x20   pub totp_enabled: bool,\n\
         \x20   #[default]\n\
         \x20   pub totp_last_used_step: Option<i64>,\n"
    } else {
        ""
    };
    let totp_test_fields = if totp {
        "            totp_secret_encrypted: Some(\"TOTP-SECRET\".to_owned()),\n\
         \x20           totp_enabled: true,\n\
         \x20           totp_last_used_step: None,\n"
    } else {
        ""
    };
    format!(
        r#"//! Generated by `autumn generate auth`.
//!
//! Edit freely — once generated, this is ordinary user code.
//! Security note: never store raw passwords, reset tokens, or TOTP secrets
//! here in the clear — only digests and encrypted blobs.
//! Secret columns are `#[private]`: they are not in JSON or `Debug` output.
//! `PasswordDigest` and `TokenDigest` have no `Serialize`. To write one on
//! purpose, call `expose_secret()`.

use crate::schema::{table};

#[autumn_web::model]
pub struct {pascal_name} {{
    pub id: i64,
    pub email: String,
    pub time_zone: Option<String>,
    #[private]
    pub password_digest: autumn_web::auth::PasswordDigest,
{totp_fields}    #[default]
    pub failed_attempts: i32,
    #[default]
    pub locked_at: Option<autumn_web::time::civil::DateTime>,
    #[private]
    pub reset_token_digest: Option<autumn_web::auth::TokenDigest>,
    pub reset_token_expires_at: Option<autumn_web::time::civil::DateTime>,
    #[private]
    pub confirm_token_digest: Option<autumn_web::auth::TokenDigest>,
    pub confirm_token_expires_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub email_confirmed_at: Option<autumn_web::time::civil::DateTime>,
    // Pending email-change target (issue #1396). Nullable: set when a change is
    // requested, cleared when the new-address token is confirmed. The old
    // `email` stays valid for sign-in until confirmation swaps it.
    #[default]
    pub pending_email: Option<String>,
    #[default]
    pub export_requested_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub delete_requested_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub delete_scheduled_at: Option<autumn_web::time::civil::DateTime>,
{role_field}    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}}

#[cfg(test)]
mod secret_column_tests {{
    use super::{pascal_name};
    use autumn_web::auth::{{PasswordDigest, TokenDigest}};
    use autumn_web::reexports::serde_json;

    fn sample() -> {pascal_name} {{
        {pascal_name} {{
            id: 1,
            email: "a@example.com".to_owned(),
            time_zone: None,
            password_digest: PasswordDigest::new("PASSWORD-SECRET"),
{totp_test_fields}            failed_attempts: 0,
            locked_at: None,
            reset_token_digest: Some(TokenDigest::new("RESET-SECRET")),
            reset_token_expires_at: None,
            confirm_token_digest: Some(TokenDigest::new("CONFIRM-SECRET")),
            confirm_token_expires_at: None,
            email_confirmed_at: None,
            pending_email: None,
            export_requested_at: None,
            delete_requested_at: None,
            delete_scheduled_at: None,
{role_test_field}            created_at: autumn_web::time::civil::DateTime::constant(2026, 1, 1, 0, 0, 0, 0),
        }}
    }}

    /// Secret columns are not in JSON.
    #[test]
    fn secret_columns_are_not_serialized() {{
        let json = serde_json::to_value(sample()).expect("serialize");
        for key in [
            "password_digest",
            "reset_token_digest",
            "confirm_token_digest",
            "totp_secret_encrypted",
        ] {{
            assert!(json.get(key).is_none(), "`{{key}}` is in JSON: {{json}}");
        }}
        assert_eq!(json["email"], "a@example.com");
    }}

    /// Secret columns are not in `Debug` output.
    #[test]
    fn secret_columns_are_not_in_debug() {{
        let debug = format!("{{:?}}", sample());
        assert!(!debug.contains("SECRET"), "{{debug}}");
    }}
}}
"#
    )
}

/// Render `src/models/recovery_code.rs` (only emitted with `--totp`).
///
/// Recovery codes are single-use: only the bcrypt `code_digest` is stored, and
/// `used_at` is stamped when a code is consumed so it can never be replayed.
pub(super) fn render_recovery_code_model_file(user_pascal: &str, user_table: &str) -> String {
    format!(
        r"//! Generated by `autumn generate auth --totp`.
//!
//! Single-use TOTP recovery codes for {user_pascal}. Edit freely.
//! Security note: only the bcrypt digest of each code is stored — never the
//! raw code. `used_at` marks a code as consumed so it cannot be reused.

use crate::schema::recovery_codes;

#[autumn_web::model]
pub struct RecoveryCode {{
    pub id: i64,
    // References {user_table}(id).
    pub user_id: i64,
    #[private]
    pub code_digest: autumn_web::auth::PasswordDigest,
    // Kept in `NewRecoveryCode` so inserts set it explicitly to `None`.
    pub used_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}}
"
    )
}

/// Render `src/models/{snake}_session.rs` — the active-login-session row and
/// the revocation APIs on the user model (issue #819).
///
/// Only the SHA-256 digest of the opaque session id is stored, so a database
/// leak cannot be replayed as a session cookie. Revocation deletes the row;
/// the per-request gate in `routes/auth.rs` treats a missing row as a revoked
/// session and 401s immediately.
#[allow(clippy::too_many_lines)]
pub(super) fn render_session_model_file(
    user_pascal: &str,
    user_snake: &str,
    user_table: &str,
) -> String {
    let sess_table = sessions_table_name(user_snake);
    format!(
        r#"//! Generated by `autumn generate auth`.
//!
//! Active login sessions for {user_pascal} — one row per logged-in device.
//! Edit freely — once generated, this is ordinary user code.
//!
//! Security notes:
//! - `token_digest` is the SHA-256 of the opaque server-side session id;
//!   the raw id is never stored, so a database leak cannot be replayed as
//!   a session cookie.
//! - Revocation deletes the row. The per-request gate in `routes/auth.rs`
//!   (`require_tracked_session`) treats a missing row as revoked and
//!   responds 401 immediately, even if the cookie is replayed.
//! - Revoke through the functions here, not with a plain `DELETE`. They also
//!   tell the session store, which can hold a copy of the session elsewhere.

use autumn_web::auth::TokenDigest;
use diesel::prelude::*;
use diesel_async::AsyncConnection as _;
use diesel_async::RunQueryDsl;

use crate::models::{user_snake}::{user_pascal};
use crate::schema::{sess_table};

#[autumn_web::model]
pub struct {user_pascal}Session {{
    pub id: i64,
    // References {user_table}(id).
    pub user_id: i64,
    #[private]
    pub token_digest: autumn_web::auth::TokenDigest,
    pub ip: String,
    pub user_agent: String,
    pub ua_family: String,
    pub ua_os: String,
    pub ua_device: String,
    #[default]
    pub label: Option<String>,
    #[default]
    pub last_seen_at: autumn_web::time::civil::DateTime,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}}

impl {user_pascal}Session {{
    /// Human-readable device line for the sessions page, preferring the
    /// user-set label over the parsed User-Agent.
    #[must_use]
    pub fn device_description(&self) -> String {{
        if let Some(label) = self.label.as_deref().filter(|l| !l.trim().is_empty()) {{
            return label.to_owned();
        }}
        match (self.ua_family.as_str(), self.ua_os.as_str()) {{
            ("" | "Unknown", "" | "Unknown") => "Unknown device".to_owned(),
            (family, "" | "Unknown") => family.to_owned(),
            ("" | "Unknown", os) => os.to_owned(),
            (family, os) => format!("{{family}} on {{os}}"),
        }}
    }}
}}

/// Active-session APIs available from any request handler that has loaded
/// the current user (issue #819).
impl {user_pascal} {{
    /// All active login sessions for this account, most recently seen first.
    pub async fn sessions(
        &self,
        conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    ) -> autumn_web::AutumnResult<Vec<{user_pascal}Session>> {{
        {sess_table}::table
            .filter({sess_table}::user_id.eq(self.id))
            .order({sess_table}::last_seen_at.desc())
            .select({user_pascal}Session::as_select())
            .load(conn)
            .await
            .map_err(|e| {{
                autumn_web::AutumnError::internal_server_error_msg(format!(
                    "Failed to load sessions: {{e}}"
                ))
            }})
    }}

    /// Revoke a single session by row id. Scoped to this account — revoking
    /// another user's session id is a no-op. Returns `true` when a session
    /// was actually revoked.
    pub async fn revoke_session(
        &self,
        conn: &mut ::autumn_web::RuntimeConnection,
        state: &autumn_web::AppState,
        session_id: i64,
    ) -> autumn_web::AutumnResult<bool> {{
        let user_id = self.id;
        let state = state.clone();
        conn.transaction::<_, diesel::result::Error, _>(async move |conn| {{
            let digests: Vec<TokenDigest> = diesel::delete(
                {sess_table}::table
                    .filter({sess_table}::id.eq(session_id))
                    .filter({sess_table}::user_id.eq(user_id)),
            )
            .returning({sess_table}::token_digest)
            .get_results(conn)
            .await?;
            notify_session_store(&state, &digests).await?;
            Ok(digests.len() == 1)
        }})
        .await
        .map_err(revoke_error)
    }}

    /// Revoke every session except the one identified by
    /// `current_token_digest` ("sign out everywhere else"). Returns the
    /// number of sessions revoked.
    pub async fn revoke_other_sessions(
        &self,
        conn: &mut ::autumn_web::RuntimeConnection,
        state: &autumn_web::AppState,
        current_token_digest: &str,
    ) -> autumn_web::AutumnResult<usize> {{
        let user_id = self.id;
        let state = state.clone();
        let current = current_token_digest.to_owned();
        conn.transaction::<_, diesel::result::Error, _>(async move |conn| {{
            revoke_session_rows(conn, &state, user_id, Some(&current)).await
        }})
        .await
        .map_err(revoke_error)
    }}

    /// Revoke every session for this account, including the current one.
    pub async fn revoke_all_sessions(
        &self,
        conn: &mut ::autumn_web::RuntimeConnection,
        state: &autumn_web::AppState,
    ) -> autumn_web::AutumnResult<usize> {{
        let user_id = self.id;
        let state = state.clone();
        conn.transaction::<_, diesel::result::Error, _>(async move |conn| {{
            revoke_session_rows(conn, &state, user_id, None).await
        }})
        .await
        .map_err(revoke_error)
    }}
}}

/// Delete the tracked rows of an account and tell the session store. With
/// `keep_token_digest`, that session stays signed in. Returns the number of
/// sessions revoked.
///
/// Call it inside a transaction, next to the change that revokes the
/// sessions. A session store can copy sessions to an edge that never runs
/// `require_tracked_session`. If the store cannot remove a copy, this returns
/// an error, the transaction rolls back, and the user can try again.
pub async fn revoke_session_rows(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    state: &autumn_web::AppState,
    user_id: i64,
    keep_token_digest: Option<&str>,
) -> Result<usize, diesel::result::Error> {{
    let digests: Vec<TokenDigest> = diesel::delete(
        {sess_table}::table
            .filter({sess_table}::user_id.eq(user_id))
            // A digest is never empty, so `""` keeps no row.
            .filter({sess_table}::token_digest.ne(keep_token_digest.unwrap_or_default())),
    )
    .returning({sess_table}::token_digest)
    .get_results(conn)
    .await?;
    notify_session_store(state, &digests).await?;
    Ok(digests.len())
}}

/// Pass the revoked digests to the session store. The error is a diesel
/// error, so it rolls the transaction back.
async fn notify_session_store(
    state: &autumn_web::AppState,
    digests: &[TokenDigest],
) -> Result<(), diesel::result::Error> {{
    autumn_web::session::revoke_digests(state, digests)
        .await
        .map_err(|error| {{
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::Unknown,
                Box::new(error.to_string()),
            )
        }})
}}

fn revoke_error(error: diesel::result::Error) -> autumn_web::AutumnError {{
    autumn_web::AutumnError::internal_server_error_msg(format!(
        "Failed to revoke sessions: {{error}}"
    ))
}}
"#
    )
}

/// Render `src/models/{snake}_remember_token.rs` — the persistent remember-me
/// chain row and its CRUD, plus a bulk-revocation method on the user model
/// (issue #1397).
///
/// Only the SHA-256 hash of the current token is stored; the raw token lives
/// only in the cookie. `series` is the stable per-device lookup key and
/// `token_hash` rotates on every use so a replayed rotated-out cookie is
/// detected as theft (see `routes/auth.rs::remember_me`).
#[allow(clippy::too_many_lines)]
pub(super) fn render_remember_model_file(
    user_pascal: &str,
    user_snake: &str,
    user_table: &str,
) -> String {
    let rem_table = remember_table_name(user_snake);
    format!(
        r#"//! Generated by `autumn generate auth`.
//!
//! Persistent "remember-me" login chains for {user_pascal} (issue #1397).
//! Edit freely — once generated, this is ordinary user code.
//!
//! Security notes:
//! - `token_hash` is the SHA-256 of the current rotating token; the raw token
//!   is never stored, so a database leak cannot be replayed as a cookie.
//! - `series` is stable across rotations for one device chain; `token_hash`
//!   rotates on every use. Replaying a rotated-out token for a known series is
//!   detected as theft and nukes the whole chain — see `routes/auth.rs`.

use diesel::prelude::*;
use diesel_async::RunQueryDsl;

use crate::models::{user_snake}::{user_pascal};
use crate::schema::{rem_table};

#[autumn_web::model]
pub struct {user_pascal}RememberToken {{
    pub id: i64,
    /// Stable, opaque per-device lookup key.
    pub series: String,
    // References {user_table}(id).
    pub user_id: i64,
    /// SHA-256 hash of the current rotating token (never the raw token).
    #[private]
    pub token_hash: autumn_web::auth::TokenDigest,
    /// SHA-256 hash of the token that was just rotated out, accepted during the
    /// grace window so benign concurrent requests do not false-fire theft
    /// detection (issue #1397).
    #[default]
    #[private]
    pub previous_token_hash: Option<autumn_web::auth::TokenDigest>,
    /// When the current token was minted (the last rotation); bounds how long
    /// `previous_token_hash` stays acceptable.
    #[default]
    pub rotated_at: Option<autumn_web::time::civil::DateTime>,
    pub expires_at: autumn_web::time::civil::DateTime,
    pub ip: String,
    pub user_agent: String,
    pub ua_family: String,
    pub ua_os: String,
    pub ua_device: String,
    #[default]
    pub label: Option<String>,
    #[default]
    pub last_used_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}}

impl {user_pascal}RememberToken {{
    /// Absolute expiry as an instant, for `autumn_web::auth::evaluate_remember`.
    /// The column holds a UTC wall-clock time; one past the end of the
    /// supported range reads as the latest representable instant.
    #[must_use]
    pub fn expires_at_utc(&self) -> autumn_web::time::Timestamp {{
        autumn_web::time::tz::TimeZone::UTC
            .to_timestamp(self.expires_at)
            .unwrap_or(autumn_web::time::Timestamp::MAX)
    }}

    /// Human-readable device line for the sessions page, preferring the
    /// user-set label over the parsed User-Agent (mirrors the active-session
    /// row's `device_description`).
    #[must_use]
    pub fn device_description(&self) -> String {{
        if let Some(label) = self.label.as_deref().filter(|l| !l.trim().is_empty()) {{
            return label.to_owned();
        }}
        match (self.ua_family.as_str(), self.ua_os.as_str()) {{
            ("" | "Unknown", "" | "Unknown") => "Unknown device".to_owned(),
            (family, "" | "Unknown") => family.to_owned(),
            ("" | "Unknown", os) => os.to_owned(),
            (family, os) => format!("{{family}} on {{os}}"),
        }}
    }}
}}

/// Persist a new remember chain for a successful "remember me" login.
pub async fn insert_remember_token(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    row: New{user_pascal}RememberToken,
) -> autumn_web::AutumnResult<()> {{
    diesel::insert_into({rem_table}::table)
        .values(row)
        .execute(conn)
        .await
        .map_err(|e| {{
            autumn_web::AutumnError::internal_server_error_msg(format!(
                "Failed to persist remember token: {{e}}"
            ))
        }})?;
    Ok(())
}}

/// Look a chain up by its stable series id.
pub async fn find_remember_token(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    series: &str,
) -> autumn_web::AutumnResult<Option<{user_pascal}RememberToken>> {{
    {rem_table}::table
        .filter({rem_table}::series.eq(series))
        .select({user_pascal}RememberToken::as_select())
        .first(conn)
        .await
        .optional()
        .map_err(|e| {{
            autumn_web::AutumnError::internal_server_error_msg(format!(
                "Failed to load remember token: {{e}}"
            ))
        }})
}}

/// Atomically rotate a chain (compare-and-swap): move the current `token_hash`
/// into `previous_token_hash`, install `new_hash`, stamp `rotated_at`/
/// `last_used_at`, and extend the sliding expiry — but ONLY if the row still
/// carries `old_hash`. Returns the number of rows affected (0 when a sibling
/// request already rotated the chain, 1 on success), so the caller can detect a
/// lost race and re-evaluate rather than silently double-rotating (issue #1397).
pub async fn rotate_remember_token(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    series: &str,
    old_hash: &str,
    new_hash: &str,
    new_expiry: autumn_web::time::civil::DateTime,
    now: autumn_web::time::civil::DateTime,
) -> autumn_web::AutumnResult<usize> {{
    diesel::update(
        {rem_table}::table
            .filter({rem_table}::series.eq(series))
            .filter({rem_table}::token_hash.eq(old_hash)),
    )
    .set((
        {rem_table}::previous_token_hash.eq(Some(old_hash)),
        {rem_table}::token_hash.eq(new_hash),
        {rem_table}::rotated_at.eq(Some(autumn_web::db::SqlDateTime::from(now))),
        {rem_table}::expires_at.eq(autumn_web::db::SqlDateTime::from(new_expiry)),
        {rem_table}::last_used_at.eq(Some(autumn_web::db::SqlDateTime::from(now))),
    ))
    .execute(conn)
    .await
    .map_err(|e| {{
        autumn_web::AutumnError::internal_server_error_msg(format!(
            "Failed to rotate remember token: {{e}}"
        ))
    }})
}}

/// Delete a single chain by series (theft / this-device logout revocation).
pub async fn delete_remember_series(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    series: &str,
) -> autumn_web::AutumnResult<usize> {{
    diesel::delete({rem_table}::table.filter({rem_table}::series.eq(series)))
        .execute(conn)
        .await
        .map_err(|e| {{
            autumn_web::AutumnError::internal_server_error_msg(format!(
                "Failed to delete remember token: {{e}}"
            ))
        }})
}}

/// Delete every remember-me chain of an account. Returns the number deleted.
///
/// Call it inside the transaction of each credential change (password, second
/// factor, passkey). A remember-me cookie signs in with no password and no
/// second factor, so a chain that stays undoes the change.
pub async fn revoke_remember_rows(
    conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    user_id: i64,
) -> Result<usize, diesel::result::Error> {{
    diesel::delete({rem_table}::table.filter({rem_table}::user_id.eq(user_id)))
        .execute(conn)
        .await
}}

impl {user_pascal} {{
    /// All persistent remember-me chains for this account, most recently used
    /// first, so they can be listed as their own entries on the device page and
    /// revoked individually (issue #1397.6).
    pub async fn remember_tokens(
        &self,
        conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    ) -> autumn_web::AutumnResult<Vec<{user_pascal}RememberToken>> {{
        {rem_table}::table
            .filter({rem_table}::user_id.eq(self.id))
            .order({rem_table}::created_at.desc())
            .select({user_pascal}RememberToken::as_select())
            .load(conn)
            .await
            .map_err(|e| {{
                autumn_web::AutumnError::internal_server_error_msg(format!(
                    "Failed to load remember tokens: {{e}}"
                ))
            }})
    }}

    /// Revoke a single remember chain by `series`, scoped to this account so a
    /// user can never revoke another account's chain. Returns `true` when a
    /// chain was actually revoked (issue #1397.6).
    pub async fn revoke_remember_series(
        &self,
        conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
        series: &str,
    ) -> autumn_web::AutumnResult<bool> {{
        let rows = diesel::delete(
            {rem_table}::table
                .filter({rem_table}::series.eq(series))
                .filter({rem_table}::user_id.eq(self.id)),
        )
        .execute(conn)
        .await
        .map_err(|e| {{
            autumn_web::AutumnError::internal_server_error_msg(format!(
                "Failed to revoke remember chain: {{e}}"
            ))
        }})?;
        Ok(rows == 1)
    }}

    /// Revoke every remember chain for this account. Used on "sign out
    /// everywhere else" and on credential change, where every persistent login
    /// is suspect — a replayed remember cookie afterwards finds no row and is
    /// rejected. Returns the number of chains revoked.
    pub async fn revoke_all_remember_tokens(
        &self,
        conn: &mut impl diesel_async::AsyncConnection<Backend = ::autumn_web::RuntimeBackend>,
    ) -> autumn_web::AutumnResult<usize> {{
        revoke_remember_rows(conn, self.id)
            .await
            .map_err(|e| {{
                autumn_web::AutumnError::internal_server_error_msg(format!(
                    "Failed to revoke remember tokens: {{e}}"
                ))
            }})
    }}
}}
"#
    )
}

/// Field tokens for the `magic_link_tokens` table (issue #1328), shared by the
/// schema append and its destroy revert so they stay byte-identical. `id` and
/// `created_at` are added automatically by `append_schema_table`.
pub(super) fn magic_link_token_fields() -> Vec<crate::generate::dsl::Field> {
    [
        "user_id:i64",
        "token_digest:String",
        "expires_at:NaiveDateTime",
        "consumed_at:Option<NaiveDateTime>",
    ]
    .iter()
    .map(|t| {
        crate::generate::dsl::parse_field(t).expect("magic-link field tokens are always valid")
    })
    .collect()
}

/// Render `src/models/magic_link_token.rs` — the passwordless login-token row
/// (issue #1328).
///
/// Mirrors the reset-token invariants: only the SHA-256 digest of the raw
/// token is stored (`token_digest`), never the raw token. `consumed_at` is the
/// single-use marker (set on the first successful verify), and `expires_at`
/// enforces the configurable TTL. Unknown/expired/consumed tokens are all
/// rejected with the same generic failure — see `routes/auth.rs`.
pub(super) fn render_magic_link_token_model_file(user_pascal: &str, user_table: &str) -> String {
    format!(
        r"//! Generated by `autumn generate auth --magic-link`.
//!
//! Passwordless magic-link login tokens for {user_pascal}. Edit freely.
//! Security note: only the SHA-256 digest of each raw token is stored — never
//! the raw token, which appears only in the emailed link. `consumed_at` marks a
//! token as used so it cannot be replayed; `expires_at` enforces the TTL.

use crate::schema::magic_link_tokens;

#[autumn_web::model]
pub struct MagicLinkToken {{
    pub id: i64,
    // References {user_table}(id).
    pub user_id: i64,
    #[private]
    pub token_digest: autumn_web::auth::TokenDigest,
    pub expires_at: autumn_web::time::civil::DateTime,
    // Single-use marker: set to `now` on the first successful verify. A second
    // verify of the same token finds it non-NULL and is rejected.
    pub consumed_at: Option<autumn_web::time::civil::DateTime>,
    #[default]
    pub created_at: autumn_web::time::civil::DateTime,
}}
"
    )
}

/// Magic-link cleanup injected into a credential-change transaction (issues
/// #1328 hardening): when the account's password or email is changed, delete the
/// user's outstanding `magic_link_tokens` in the SAME transaction so a link
/// minted/intercepted before the change cannot sign the account in afterwards
/// (magic-link auth matches an unconsumed, unexpired token, keyed by user id and
/// independent of the changed credential). Emitted only under `--magic-link` —
/// the table exists only then — and empty otherwise. Assumes a `user_id` binding
/// (`let {snake}_id = {snake}.id;`) and a `conn` transaction handle are in scope,
/// matching the `change_password` / `confirm_email_change` transactions.
pub(super) fn magic_link_credential_clear_txn_src(snake_name: &str) -> String {
    const TPL: &str = r"            // Invalidate any outstanding magic-link login tokens in the SAME
            // transaction: a link minted before this credential change must not
            // sign the account in afterwards (magic-link auth matches an
            // unconsumed, unexpired token, keyed by user id and independent of
            // the changed credential).
            diesel::delete(
                magic_link_tokens::table.filter(magic_link_tokens::user_id.eq(__SNAKE___id)),
            )
            .execute(conn)
            .await?;
";
    TPL.replace("__SNAKE__", snake_name)
}
