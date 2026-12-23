//! `autumn generate auth --roles`: a `role` column and the session role.
//!
//! `#[secured("admin")]` and `autumn-admin-plugin` read `session["role"]`. A
//! sign-in keeps the session data that is already in the browser, so every
//! place that writes the signed-in identity must also write the role.

use std::fmt::Write as _;

/// The start of the line that writes the configured auth key at sign-in.
const SIGN_IN: &str = "session.insert(state.auth_session_key(), ";
/// The line that drops the signed-in identity before a TOTP check.
const SIGN_OUT: &str = "session.remove(state.auth_session_key()).await;";
/// The start of the line that writes the identity from a remember-me cookie.
const RESTORE: &str = "session.insert(auth_session_key, ";

/// Add the role to each sign-in, sign-out and restore of the rendered
/// `src/routes/auth.rs`.
pub(super) fn with_session_role(routes: &str, snake_name: &str, table: &str) -> String {
    let mut out = String::with_capacity(routes.len() + 2048);
    for line in routes.split_inclusive('\n') {
        let code = line.trim_start();
        let indent = &line[..line.len() - code.len()];
        out.push_str(line);
        if code.starts_with(SIGN_IN) {
            let _ = write!(
                out,
                "{indent}// `#[secured(\"…\")]` reads this key. Always write it: the session can\n\
                 {indent}// still hold the role of the account that used this browser before.\n\
                 {indent}session.insert(\"role\", {snake_name}.role.as_deref().unwrap_or_default()).await;\n"
            );
        } else if code.starts_with(SIGN_OUT) {
            let _ = writeln!(out, "{indent}session.remove(\"role\").await;");
        } else if code.starts_with(RESTORE) {
            let _ = write!(
                out,
                "{indent}// Read the role from the table. If the read fails, the session has none.\n\
                 {indent}let role: Option<String> = match pool.get().await {{\n\
                 {indent}    Ok(mut db) => {table}::table\n\
                 {indent}        .find({snake_name}_id)\n\
                 {indent}        .select({table}::role)\n\
                 {indent}        .first(&mut *db)\n\
                 {indent}        .await\n\
                 {indent}        .ok()\n\
                 {indent}        .flatten(),\n\
                 {indent}    Err(_) => None,\n\
                 {indent}}};\n\
                 {indent}session.insert(\"role\", role.as_deref().unwrap_or_default()).await;\n"
            );
        }
    }
    out
}

/// Add the role to the commented example code in `src/routes/oauth.rs`. The app
/// author completes that callback, so the example must show the role too.
pub(super) fn with_oauth_role_notes(routes: &str) -> String {
    let mut out = String::with_capacity(routes.len() + 512);
    for line in routes.split_inclusive('\n') {
        out.push_str(line);
        let Some(at) = line.find("session.") else {
            continue;
        };
        let (prefix, code) = line.split_at(at);
        if !prefix.trim_start().starts_with("//") || prefix.contains('`') {
            continue;
        }
        if code.starts_with("session.insert(&auth_cfg.session_key, ") {
            let _ = writeln!(
                out,
                "{prefix}session.insert(\"role\", local_user.role.as_deref().unwrap_or_default()).await;"
            );
        } else if code.starts_with("session.remove(&auth_cfg.session_key)") {
            let _ = writeln!(out, "{prefix}session.remove(\"role\").await;");
        }
    }
    out
}

/// The two parts of `passkey_login_finish` that carry the role: read it before
/// the session changes, and write it with the identity.
pub(super) fn passkey_role_parts(
    snake_name: &str,
    table: &str,
    roles: bool,
) -> (String, &'static str) {
    if !roles {
        return (String::new(), "");
    }
    (
        format!(
            "    let role: Option<String> = crate::schema::{table}::table\n\
             \x20       .find({snake_name}_id)\n\
             \x20       .select(crate::schema::{table}::role)\n\
             \x20       .first(&mut *db)\n\
             \x20       .await\n\
             \x20       .map_err(|_| AutumnError::unauthorized_msg(\"User not found.\"))?;\n"
        ),
        "    session.insert(\"role\", role.as_deref().unwrap_or_default()).await;\n",
    )
}

/// The `--roles` section of the generated `docs/guide/authentication.md`.
pub(super) fn docs_section(snake_name: &str, table: &str) -> String {
    format!(
        "\n## Roles\n\n\
         `{table}.role` holds one role, or `NULL`. Each sign-in copies it to the\n\
         session key `role`, which `#[secured(\"admin\")]` and `autumn-admin-plugin` read.\n\
         No form sets it: `role` is `#[default]`, so `New…` does not have the field.\n\n\
         Make the first admin with SQL, then sign in again:\n\n\
         ```sql\n\
         UPDATE {table} SET role = 'admin' WHERE email = 'you@example.com';\n\
         ```\n\n\
         An open session keeps the role it got at sign-in. If you take a role away,\n\
         compare `{snake_name}.role` in the handler where the change must apply at once.\n"
    )
}
