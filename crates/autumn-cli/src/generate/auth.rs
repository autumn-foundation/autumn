//! `autumn generate auth` — generate a complete browser authentication flow.
//!
//! Creates a User model, Diesel migration, auth route handlers (signup / login /
//! logout / account / forgot-password / reset-password), generated request-level
//! tests, and a documentation file — all as ordinary app-owned code that the
//! user can edit freely after generation.
//!
//! Security properties of the generated code:
//! - Passwords are hashed with bcrypt (cost=12) via `autumn_web::auth`.
//! - Reset tokens are random values; only SHA-256 digests are persisted.
//! - Duplicate signup and failed login return identical non-enumerating errors.
//! - Login and reset-password rotate the session ID (prevents session fixation).
//! - Logout clears the session data and rotates the ID, invalidating the old
//!   session (old cookie cannot be replayed) while carrying a one-shot notice.

// This module still calls `process::exit`. Return errors to `main` instead,
// then remove this line.
#![allow(clippy::exit)]

use std::path::Path;

use super::emit::Plan;
use super::model::ensure_cargo_dependencies;
use super::naming::{pascal, pluralize, snake};
use super::schema_edit::{
    add_mod_declaration, add_remember_middleware_to_app, append_schema_table, schema_has_table,
    update_main_rs,
};
use super::{Flags, GenerateError, ensure_project_root, migration_timestamp, read_or_empty};

mod cargo_toml;
mod docs_template;
mod magic_link;
mod models;
mod oauth;
mod passkey;
mod roles;
mod routes;
mod tests_template;
mod totp;

use self::cargo_toml::{
    AUTH_EXTRA_DEPS, PASSKEY_EXTRA_DEPS, TOTP_EXTRA_DEPS, append_oauth_stubs_to_toml,
    append_webauthn_stub_to_toml, ensure_autumn_web_mail_feature, ensure_autumn_web_oauth2_feature,
    ensure_autumn_web_webauthn_feature, ensure_totp_rs_features, ensure_webauthn_rs_features,
};
pub(super) use self::cargo_toml::{remove_oauth_provider_stubs, remove_webauthn_stub};
use self::docs_template::{render_docs_file, render_gdpr_docs_file, render_sessions_docs_file};
use self::magic_link::render_2fa_tests_file;
use self::models::{
    magic_link_token_fields, remember_table_name, render_magic_link_token_model_file,
    render_migration_down, render_migration_up, render_model_file, render_recovery_code_model_file,
    render_remember_model_file, render_session_model_file, sessions_table_name,
};
use self::oauth::{
    auth_route_entries, oauth_route_entries, render_oauth_docs_file, render_oauth_migration_down,
    render_oauth_migration_up, render_oauth_routes_file,
};
use self::passkey::{
    passkey_route_entries, render_passkey_migration_down, render_passkey_migration_up,
    render_passkeys_docs_file, render_passkeys_routes_file, render_passkeys_tests_file,
    render_webauthn_credential_model_file,
};
use self::routes::render_routes_file;
use self::tests_template::{render_sessions_tests_file, render_tests_file};

/// OAuth2/OIDC options for `autumn generate auth --oauth`.
#[derive(Debug, Clone, Default)]
pub struct AuthOAuthOptions {
    /// Provider keys to scaffold (e.g. `["github", "google"]`).
    /// An empty list produces the same output as [`plan_auth`].
    pub providers: Vec<String>,
}

/// Compute the file actions for `autumn generate auth`.
///
/// Pure planning step — no I/O happens here. Tests use this directly so they
/// can inspect the emitted file list and contents without touching the disk.
///
/// # Errors
/// Returns [`GenerateError::NotInProject`] when run outside an Autumn project
/// root, or [`GenerateError::InvalidName`] for a bad resource name.
#[allow(dead_code)]
pub fn plan_auth(project_root: &Path, name: &str, timestamp: &str) -> Result<Plan, GenerateError> {
    plan_auth_with_providers(project_root, name, timestamp, &[], false)
}

pub fn plan_auth_with_providers(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    providers: &[String],
    totp: bool,
) -> Result<Plan, GenerateError> {
    plan_auth_with_providers_ex(
        project_root,
        name,
        timestamp,
        providers,
        AuthFeatures {
            totp,
            ..AuthFeatures::default()
        },
    )
}

/// Extended base scaffold that additionally threads the `--magic-link` flag
/// (issue #1328) through the migration, model, schema, routes, docs, and tests.
///
/// The base plan reads `totp` and `magic_link`. [`plan_auth_full_ex`] adds
/// the passkey artifacts.
///
/// # Errors
/// Same as [`plan_auth`].
pub fn plan_auth_with_providers_ex(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    providers: &[String],
    features: AuthFeatures,
) -> Result<Plan, GenerateError> {
    // `autumn destroy auth` skips the generate-only shared-layout preflight by calling
    // `plan_auth_full_for_revert` instead.
    plan_auth_with_providers_ex_impl(
        project_root,
        name,
        timestamp,
        providers,
        features,
        PlanPurpose::Generate,
    )
}

/// The optional parts of `autumn generate auth`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "one named field per independent command-line flag"
)]
pub struct AuthFeatures {
    /// `--totp`: TOTP two-factor login and recovery codes.
    pub totp: bool,
    /// `--passkeys`: `WebAuthn` passkeys.
    pub passkeys: bool,
    /// `--magic-link`: passwordless email login (issue #1328).
    pub magic_link: bool,
    /// `--roles`: a `role` column that each sign-in copies to the session.
    pub roles: bool,
}

/// Whether a plan is computed to generate files or to revert them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlanPurpose {
    /// `autumn generate auth`: runs the shared-layout preflight.
    Generate,
    /// `autumn destroy auth`: skips that preflight.
    Revert,
}

/// Shared implementation of [`plan_auth_with_providers_ex`]. [`PlanPurpose::Revert`]
/// suppresses the generate-only shared-layout preflight so `autumn destroy
/// auth` (which recomputes this same plan before [`Plan::revert`]) can remove
/// generated files even in a project whose shared `pub fn layout` is missing or
/// renamed — a regression the preflight would otherwise introduce.
#[allow(clippy::too_many_lines)]
fn plan_auth_with_providers_ex_impl(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    providers: &[String],
    features: AuthFeatures,
    purpose: PlanPurpose,
) -> Result<Plan, GenerateError> {
    let AuthFeatures {
        totp, magic_link, ..
    } = features;
    let for_revert = purpose == PlanPurpose::Revert;
    ensure_project_root(project_root)?;
    super::model::validate_resource_name(name)?;
    // `destroy auth` must still remove a resource generated before this check.
    if !for_revert {
        super::model::validate_table_inference(name)?;
    }

    // Backend-aware DDL (#1927): SQLite gets `INTEGER PRIMARY KEY AUTOINCREMENT` and
    // `CURRENT_TIMESTAMP` instead of Postgres `BIGSERIAL`/`NOW()`. Generate and destroy read the
    // same config, so a `destroy auth` round-trip recomputes identical migrations.
    let backend = super::detect_backend(project_root);

    let pascal_name = pascal(name);
    let snake_name = snake(name);
    let table = pluralize(&snake_name);

    // `--totp` always emits a `recovery_code` model and `recovery_codes` table, so an auth resource
    // with either name would emit the same file and `CREATE TABLE` twice.
    if totp && (snake_name == "recovery_code" || table == "recovery_codes") {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "collides with the reserved `recovery_code` model/table generated by \
             `--totp`; choose a different resource name."
                .to_owned(),
        ));
    }

    // `--magic-link` always emits a `magic_link_token` model and `magic_link_tokens` table, so an
    // auth resource with either name would collide with them.
    if magic_link && (snake_name == "magic_link_token" || table == "magic_link_tokens") {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "collides with the reserved `magic_link_token` model/table generated by \
             `--magic-link`; choose a different resource name."
                .to_owned(),
        ));
    }

    // The generated views render through the app's shared
    // `crate::layout(title, current_path, flash, content)` (#1353). Fail early with an actionable
    // message when `src/main.rs` has no `pub fn layout` with that 4-arg signature. Same preflight
    // as the scaffold generator (#1130).
    //
    // Skipped on revert: `autumn destroy auth` recomputes this plan and must still remove the
    // generated files from a project whose layout is missing or renamed.
    if !for_revert {
        let main_for_layout_check = project_root.join("src").join("main.rs");
        let main_src = match std::fs::read_to_string(&main_for_layout_check) {
            Ok(src) => src,
            // A missing `main.rs` reports the actionable layout error below.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(GenerateError::Io(e)),
        };
        if !super::scaffold::has_shared_layout(&main_src) {
            return Err(GenerateError::Config(
                "`autumn generate auth` requires a shared `pub fn layout` in src/main.rs \
                 so the generated views can render through \
                 `crate::layout(title, current_path, flash, content)` (4 args). Run this inside \
                 an app created by `autumn new`, or add a shared \
                 `pub fn layout(title: &str, current_path: &str, flash: maud::Markup, content: maud::Markup) -> maud::Markup` \
                 to src/main.rs and re-run."
                    .to_owned(),
            ));
        }
    }

    let mut plan = Plan::new(project_root);

    // ── Migration ──────────────────────────────────────────────────────────
    let mig_dir = project_root
        .join("migrations")
        .join(format!("{timestamp}_create_{table}"));
    plan.create(
        mig_dir.join("up.sql"),
        render_migration_up(backend, &snake_name, &table, features),
    );
    plan.create(
        mig_dir.join("down.sql"),
        render_migration_down(&snake_name, &table, features),
    );

    // ── Model ──────────────────────────────────────────────────────────────
    let models_dir = project_root.join("src").join("models");
    plan.create(
        models_dir.join(format!("{snake_name}.rs")),
        render_model_file(&pascal_name, &snake_name, &table, features),
    );
    let model_mod_path = models_dir.join("mod.rs");
    let mut model_mod = add_mod_declaration(&read_or_empty(&model_mod_path), &snake_name);
    if totp {
        plan.create(
            models_dir.join("recovery_code.rs"),
            render_recovery_code_model_file(&pascal_name, &table),
        );
        model_mod = add_mod_declaration(&model_mod, "recovery_code");
    }
    // Active login sessions (issue #819) live in their own model + table.
    plan.create(
        models_dir.join(format!("{snake_name}_session.rs")),
        render_session_model_file(&pascal_name, &snake_name, &table),
    );
    let session_mod_name = format!("{snake_name}_session");
    model_mod = add_mod_declaration(&model_mod, &session_mod_name);
    // Persistent remember-me chains (issue #1397) live in their own model + table.
    plan.create(
        models_dir.join(format!("{snake_name}_remember_token.rs")),
        render_remember_model_file(&pascal_name, &snake_name, &table),
    );
    let remember_mod_name = format!("{snake_name}_remember_token");
    model_mod = add_mod_declaration(&model_mod, &remember_mod_name);
    // Passwordless magic-link tokens (#1328) live in their own model + table.
    if magic_link {
        plan.create(
            models_dir.join("magic_link_token.rs"),
            render_magic_link_token_model_file(&pascal_name, &table),
        );
        model_mod = add_mod_declaration(&model_mod, "magic_link_token");
    }
    plan.modify(model_mod_path.clone(), model_mod);
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: model_mod_path.clone(),
        name: snake_name.clone(),
    });
    if totp {
        plan.push_revert(crate::generate::emit::Revert::ModDecl {
            path: model_mod_path.clone(),
            name: "recovery_code".to_owned(),
        });
    }
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: model_mod_path.clone(),
        name: session_mod_name,
    });
    if magic_link {
        plan.push_revert(crate::generate::emit::Revert::ModDecl {
            path: model_mod_path.clone(),
            name: "magic_link_token".to_owned(),
        });
    }
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: model_mod_path,
        name: remember_mod_name,
    });

    // ── src/schema.rs entry ────────────────────────────────────────────────
    // The model references `crate::schema::<table>`, so emit its `diesel::table!` block as
    // `generate model` does. `id` and `created_at` are added automatically.
    let mut user_field_tokens: Vec<&str> = vec![
        "email:String",
        "time_zone:Option<String>",
        "password_digest:String",
    ];
    if totp {
        user_field_tokens.push("totp_secret_encrypted:Option<String>");
        user_field_tokens.push("totp_enabled:bool");
        user_field_tokens.push("totp_last_used_step:Option<i64>");
    }
    user_field_tokens.push("failed_attempts:i32");
    user_field_tokens.push("locked_at:Option<NaiveDateTime>");
    user_field_tokens.push("reset_token_digest:Option<String>");
    user_field_tokens.push("reset_token_expires_at:Option<NaiveDateTime>");
    user_field_tokens.push("confirm_token_digest:Option<String>");
    user_field_tokens.push("confirm_token_expires_at:Option<NaiveDateTime>");
    user_field_tokens.push("email_confirmed_at:Option<NaiveDateTime>");
    user_field_tokens.push("pending_email:Option<String>");
    user_field_tokens.push("export_requested_at:Option<NaiveDateTime>");
    user_field_tokens.push("delete_requested_at:Option<NaiveDateTime>");
    user_field_tokens.push("delete_scheduled_at:Option<NaiveDateTime>");
    if features.roles {
        user_field_tokens.push("role:Option<String>");
    }
    let auth_fields: Vec<super::dsl::Field> = user_field_tokens
        .iter()
        .map(|t| super::dsl::parse_field(t).expect("auth field tokens are always valid"))
        .collect();

    let schema_path = project_root.join("src").join("schema.rs");
    let schema_existing = read_or_empty(&schema_path);
    // `--totp` adds a `recovery_codes` table; an existing one would make the migration fail with
    // "relation already exists". It is allowed only when the auth table exists too: that is a
    // re-run over our own output (`--force`, or destroy recomputing this plan, #1048), where the
    // schema append below is a no-op. The guards below follow the same rule.
    if totp
        && schema_has_table(&schema_existing, "recovery_codes")
        && !schema_has_table(&schema_existing, &table)
    {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "this project already defines a `recovery_codes` table, which `--totp` \
             needs for its helper model; rename or remove the existing table first."
                .to_owned(),
        ));
    }
    // Same guard for the session table (#819).
    let sess_table = sessions_table_name(&snake_name);
    if schema_has_table(&schema_existing, &sess_table)
        && !schema_has_table(&schema_existing, &table)
    {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!(
                "this project already defines a `{sess_table}` table, which the auth \
                 starter needs for login-session tracking; rename or remove the \
                 existing table first."
            ),
        ));
    }
    // Same guard for the remember-me helper table (issue #1397).
    let rem_table_guard = remember_table_name(&snake_name);
    if schema_has_table(&schema_existing, &rem_table_guard)
        && !schema_has_table(&schema_existing, &table)
    {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!(
                "this project already defines a `{rem_table_guard}` table, which the auth \
                 starter needs for persistent remember-me login; rename or remove the \
                 existing table first."
            ),
        ));
    }
    // Same guard for the magic-link table (#1328), under `--magic-link` only.
    if magic_link
        && schema_has_table(&schema_existing, "magic_link_tokens")
        && !schema_has_table(&schema_existing, &table)
    {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "this project already defines a `magic_link_tokens` table, which \
             `--magic-link` needs for its helper model; rename or remove the \
             existing table first."
                .to_owned(),
        ));
    }
    let mut schema_new = append_schema_table(&schema_existing, &table, &auth_fields);
    if totp {
        let recovery_fields: Vec<super::dsl::Field> = [
            "user_id:i64",
            "code_digest:String",
            "used_at:Option<NaiveDateTime>",
        ]
        .iter()
        .map(|t| super::dsl::parse_field(t).expect("recovery field tokens are always valid"))
        .collect();
        schema_new = append_schema_table(&schema_new, "recovery_codes", &recovery_fields);
    }
    let session_fields: Vec<super::dsl::Field> = [
        "user_id:i64",
        "token_digest:String",
        "ip:String",
        "user_agent:String",
        "ua_family:String",
        "ua_os:String",
        "ua_device:String",
        "label:Option<String>",
        "last_seen_at:NaiveDateTime",
    ]
    .iter()
    .map(|t| super::dsl::parse_field(t).expect("session field tokens are always valid"))
    .collect();
    schema_new = append_schema_table(&schema_new, &sess_table, &session_fields);
    // Remember-me login chains (#1397): the unique opaque `series` is the stable per-device
    // lookup key.
    let rem_table = remember_table_name(&snake_name);
    let remember_fields: Vec<super::dsl::Field> = [
        "series:String",
        "user_id:i64",
        "token_hash:String",
        "previous_token_hash:Option<String>",
        "rotated_at:Option<NaiveDateTime>",
        "expires_at:NaiveDateTime",
        "ip:String",
        "user_agent:String",
        "ua_family:String",
        "ua_os:String",
        "ua_device:String",
        "label:Option<String>",
        "last_used_at:Option<NaiveDateTime>",
    ]
    .iter()
    .map(|t| super::dsl::parse_field(t).expect("remember field tokens are always valid"))
    .collect();
    schema_new = append_schema_table(&schema_new, &rem_table, &remember_fields);
    // Magic-link tokens (#1328): only the SHA-256 digest of the raw token is stored, plus an expiry
    // and a single-use `consumed_at` marker.
    let magic_link_fields: Vec<super::dsl::Field> = magic_link_token_fields();
    if magic_link {
        schema_new = append_schema_table(&schema_new, "magic_link_tokens", &magic_link_fields);
    }
    plan.modify(schema_path.clone(), schema_new);
    plan.push_revert(crate::generate::emit::Revert::SchemaTable {
        path: schema_path.clone(),
        table: table.clone(),
        expected_block: append_schema_table("", &table, &auth_fields),
    });
    if totp {
        let recovery_fields: Vec<super::dsl::Field> = [
            "user_id:i64",
            "code_digest:String",
            "used_at:Option<NaiveDateTime>",
        ]
        .iter()
        .map(|t| super::dsl::parse_field(t).expect("recovery field tokens are always valid"))
        .collect();
        plan.push_revert(crate::generate::emit::Revert::SchemaTable {
            path: schema_path.clone(),
            table: "recovery_codes".to_owned(),
            expected_block: append_schema_table("", "recovery_codes", &recovery_fields),
        });
    }
    let sess_table_expected_block = append_schema_table("", &sess_table, &session_fields);
    plan.push_revert(crate::generate::emit::Revert::SchemaTable {
        path: schema_path.clone(),
        table: sess_table,
        expected_block: sess_table_expected_block,
    });
    // Appended before the optional magic-link table, so reverted just after it (#1397).
    let rem_table_expected_block = append_schema_table("", &rem_table, &remember_fields);
    plan.push_revert(crate::generate::emit::Revert::SchemaTable {
        path: schema_path.clone(),
        table: rem_table,
        expected_block: rem_table_expected_block,
    });
    // Magic-link table is appended last, so it is reverted first (issue #1328).
    if magic_link {
        let magic_link_expected_block =
            append_schema_table("", "magic_link_tokens", &magic_link_fields);
        plan.push_revert(crate::generate::emit::Revert::SchemaTable {
            path: schema_path,
            table: "magic_link_tokens".to_owned(),
            expected_block: magic_link_expected_block,
        });
    }

    // ── Auth routes ────────────────────────────────────────────────────────
    let routes_dir = project_root.join("src").join("routes");
    plan.create(
        routes_dir.join("auth.rs"),
        render_routes_file(&pascal_name, &snake_name, &table, providers, features),
    );
    let route_mod_path = routes_dir.join("mod.rs");
    plan.modify(
        route_mod_path.clone(),
        add_mod_declaration(&read_or_empty(&route_mod_path), "auth"),
    );
    plan.push_revert(crate::generate::emit::Revert::ModDecl {
        path: route_mod_path,
        name: "auth".to_owned(),
    });

    // ── Generated tests ────────────────────────────────────────────────────
    let tests_dir = project_root.join("tests");
    plan.create(
        tests_dir.join("auth.rs"),
        render_tests_file(&pascal_name, &snake_name, magic_link),
    );
    if totp {
        plan.create(
            tests_dir.join("auth_2fa.rs"),
            render_2fa_tests_file(&pascal_name, &snake_name),
        );
    }
    plan.create(
        tests_dir.join("auth_sessions.rs"),
        render_sessions_tests_file(&pascal_name, &snake_name),
    );

    // ── Documentation ─────────────────────────────────────────────────────
    let docs_dir = project_root.join("docs").join("guide");
    plan.create(docs_dir.join("authentication.md"), {
        let mut docs = render_docs_file(backend, &pascal_name, features);
        if features.roles {
            docs.push_str(&roles::docs_section(&snake_name, &table));
        }
        docs
    });
    plan.create(docs_dir.join("gdpr-compliance.md"), render_gdpr_docs_file());
    plan.create(
        docs_dir.join("session-management.md"),
        render_sessions_docs_file(backend, &pascal_name, &snake_name, &table),
    );

    // ── src/main.rs — module declarations + route registration ────────────
    let main_path = project_root.join("src").join("main.rs");
    let main_existing = std::fs::read_to_string(&main_path).map_err(|_| {
        GenerateError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("missing {}", main_path.display()),
        ))
    })?;
    let entries = auth_route_entries(features);
    let updated = update_main_rs(&main_existing, &["models", "routes", "schema"], &entries);
    // Wire the remember-me middleware and startup hook so the app honours the remember cookie it
    // issues (#1397).
    let updated = add_remember_middleware_to_app(&updated);
    plan.modify(main_path.clone(), updated);
    plan.push_revert(crate::generate::emit::Revert::RoutesEntries {
        path: main_path.clone(),
        entries,
    });
    plan.push_revert(crate::generate::emit::Revert::RememberMiddleware { path: main_path });

    // ── Cargo.toml deps + autumn-web/mail feature ─────────────────────────
    let cargo_toml_path = project_root.join("Cargo.toml");
    let cargo_existing = read_or_empty(&cargo_toml_path);
    let all_deps: Vec<(&str, &str)> = super::model::MODEL_DEPS
        .iter()
        .copied()
        .chain(AUTH_EXTRA_DEPS.iter().copied())
        .chain(if totp { TOTP_EXTRA_DEPS } else { &[] }.iter().copied())
        .collect();
    // `ensure_cargo_dependencies` is name-only, so an app pinning an older crate keeps it. The
    // generated code needs the `rand` 0.10 API, so warn.
    super::model::warn_if_existing_dep_below_version(&mut plan, &cargo_existing, "rand", 0, 10);
    // The `--totp` routes use `base64`'s `Engine` API; warn on a pin below 0.22.
    if totp {
        super::model::warn_if_existing_dep_below_version(
            &mut plan,
            &cargo_existing,
            "base64",
            0,
            22,
        );
    }
    let with_deps = ensure_cargo_dependencies(&cargo_existing, &all_deps);
    // `ensure_cargo_dependencies` no-ops on an already-declared `totp-rs`, so
    // merge the required features into any pre-existing declaration.
    let with_deps = if totp {
        ensure_totp_rs_features(&with_deps)
    } else {
        with_deps
    };
    let final_cargo = ensure_autumn_web_mail_feature(&with_deps);
    if final_cargo != cargo_existing {
        plan.modify(cargo_toml_path.clone(), final_cargo);
    }
    // Pushed unconditionally: destroy recomputes this plan against the generated Cargo.toml,
    // where these deps are already present (see `plan_cargo_deps`). `src/models` is the owner dir
    // because every auth resource writes `<snake>.rs` and `<snake>_session.rs` there.
    let models_owner_dir = project_root.join("src").join("models");
    let dep_names: Vec<String> = all_deps
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !super::model::TEMPLATE_SHIPPED_CARGO_DEPS.contains(name))
        .map(str::to_owned)
        .collect();
    if !dep_names.is_empty() {
        plan.push_revert(crate::generate::emit::Revert::CargoDeps {
            path: cargo_toml_path.clone(),
            names: dep_names,
            owner_dir: models_owner_dir.clone(),
        });
    }
    plan.push_revert(crate::generate::emit::Revert::CargoAutumnWebFeature {
        path: cargo_toml_path,
        feature: "mail".to_owned(),
        owner_dir: Some(models_owner_dir),
    });

    Ok(plan)
}

/// Compute the file actions for `autumn generate auth --oauth <providers>`.
///
/// When `oauth.providers` is empty this is identical to [`plan_auth`].
/// When providers are specified the plan additionally includes:
/// - An `oauth_identities` migration keyed by `(provider, subject)`.
/// - `src/routes/oauth.rs` with `oauth_redirect` and `oauth_callback` handlers.
/// - `docs/guide/oauth.md` covering provider setup, security properties, and troubleshooting.
/// - The `oauth2` feature on `autumn-web` in `Cargo.toml`.
///
/// # Errors
/// Same as [`plan_auth`].
///
/// Retained as stable public API; internal call sites use [`plan_auth_full`].
#[allow(dead_code)]
pub fn plan_auth_with_options(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    oauth: &AuthOAuthOptions,
) -> Result<Plan, GenerateError> {
    plan_auth_options_impl(
        project_root,
        name,
        timestamp,
        oauth,
        AuthFeatures::default(),
        PlanPurpose::Generate,
    )
}

/// Compute the file actions for `autumn generate auth [--oauth …] [--totp]`.
///
/// Layers optional TOTP two-factor authentication on top of the base (and
/// optional OAuth) auth scaffold.
///
/// # Errors
/// Same as [`plan_auth`].
#[allow(dead_code)]
pub fn plan_auth_full(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    oauth: &AuthOAuthOptions,
    totp: bool,
) -> Result<Plan, GenerateError> {
    plan_auth_full_ex(
        project_root,
        name,
        timestamp,
        oauth,
        AuthFeatures {
            totp,
            ..AuthFeatures::default()
        },
    )
}

/// Compute the file actions for
/// `autumn generate auth [--oauth …] [--totp] [--passkeys] [--magic-link]`.
///
/// Extended version of [`plan_auth_full`] that also supports `WebAuthn`
/// passkeys and passwordless email magic-link login (issue #1328). Each
/// feature composes with the others and with `--oauth`.
///
/// # Errors
/// Same as [`plan_auth`].
pub fn plan_auth_full_ex(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    oauth: &AuthOAuthOptions,
    features: AuthFeatures,
) -> Result<Plan, GenerateError> {
    plan_auth_options_impl(
        project_root,
        name,
        timestamp,
        oauth,
        features,
        PlanPurpose::Generate,
    )
}

/// Compute the file actions for `autumn destroy auth …`.
///
/// Identical to [`plan_auth_full_ex`] except it recomputes the plan for the
/// revert path: it skips the generate-only shared-layout preflight so cleanup
/// still succeeds in a project whose shared `pub fn layout` is missing or
/// renamed (e.g. one scaffolded by an older CLI). `autumn destroy auth` reverts
/// the returned plan; the preflight would otherwise hard-fail the destroy
/// before any generated file is removed (issue #1353 follow-up).
///
/// # Errors
/// Same as [`plan_auth_full_ex`], minus the shared-layout preflight.
pub fn plan_auth_full_for_revert(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    oauth: &AuthOAuthOptions,
    features: AuthFeatures,
) -> Result<Plan, GenerateError> {
    plan_auth_options_impl(
        project_root,
        name,
        timestamp,
        oauth,
        features,
        PlanPurpose::Revert,
    )
}

/// Shared implementation: base (optionally TOTP-aware, optionally passkey-aware,
/// optionally magic-link-aware) scaffold plus, when providers are supplied, the
/// OAuth artifacts.
#[allow(clippy::too_many_lines)]
fn plan_auth_options_impl(
    project_root: &Path,
    name: &str,
    timestamp: &str,
    oauth: &AuthOAuthOptions,
    features: AuthFeatures,
    purpose: PlanPurpose,
) -> Result<Plan, GenerateError> {
    let AuthFeatures { totp, passkeys, .. } = features;
    let mut plan = plan_auth_with_providers_ex_impl(
        project_root,
        name,
        timestamp,
        &oauth.providers,
        features,
        purpose,
    )?;

    // Same backend detection as the base plan (#1927).
    let backend = super::detect_backend(project_root);
    let pascal_name = pascal(name);
    let snake_name = snake(name);
    let user_table = pluralize(&snake_name);

    if !oauth.providers.is_empty() {
        // ── oauth_identities migration ─────────────────────────────────────────
        // One second after the base migration, so Diesel sees distinct versions.
        let oauth_ts_str: String = timestamp
            .parse::<i64>()
            .map_or_else(|_| format!("{timestamp}1"), |t| (t + 1).to_string());
        let mig_dir = project_root
            .join("migrations")
            .join(format!("{oauth_ts_str}_create_oauth_identities"));
        plan.create(
            mig_dir.join("up.sql"),
            render_oauth_migration_up(backend, &user_table),
        );
        plan.create(mig_dir.join("down.sql"), render_oauth_migration_down());

        // ── src/schema.rs entry for oauth_identities ───────────────────────────
        let schema_path = project_root.join("src").join("schema.rs");
        let schema_base = find_plan_content_for_path(&plan, &schema_path)
            .unwrap_or_else(|| read_or_empty(&schema_path));
        let oauth_fields: Vec<super::dsl::Field> = [
            "provider:String",
            "subject:String",
            "user_id:i64",
            "email:Option<String>",
            "name:Option<String>",
        ]
        .iter()
        .map(|t| super::dsl::parse_field(t).expect("oauth field tokens are always valid"))
        .collect();
        let updated_schema = append_schema_table(&schema_base, "oauth_identities", &oauth_fields);
        plan.modify(schema_path.clone(), updated_schema);
        plan.push_revert(crate::generate::emit::Revert::SchemaTable {
            path: schema_path,
            table: "oauth_identities".to_owned(),
            expected_block: append_schema_table("", "oauth_identities", &oauth_fields),
        });

        // ── oauth routes ───────────────────────────────────────────────────────
        let routes_dir = project_root.join("src").join("routes");
        plan.create(routes_dir.join("oauth.rs"), {
            let routes = render_oauth_routes_file(
                &pascal_name,
                &snake_name,
                &user_table,
                &oauth.providers,
                totp,
            );
            if features.roles {
                roles::with_oauth_role_notes(&routes)
            } else {
                routes
            }
        });

        // Build on the base plan's routes/mod.rs so its `pub mod auth;` is kept.
        let route_mod_path = routes_dir.join("mod.rs");
        let route_mod_base = find_plan_content_for_path(&plan, &route_mod_path)
            .unwrap_or_else(|| read_or_empty(&route_mod_path));
        let updated_route_mod = add_mod_declaration(&route_mod_base, "oauth");
        plan.modify(route_mod_path.clone(), updated_route_mod);
        plan.push_revert(crate::generate::emit::Revert::ModDecl {
            path: route_mod_path,
            name: "oauth".to_owned(),
        });

        // ── Register oauth routes in src/main.rs ───────────────────────────────
        let main_path = project_root.join("src").join("main.rs");
        let main_existing = std::fs::read_to_string(&main_path).map_err(|_| {
            GenerateError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("missing {}", main_path.display()),
            ))
        })?;
        let oauth_entries = oauth_route_entries();
        // Build on the base plan's main.rs edits, if any.
        let base_main =
            find_plan_content_for_path(&plan, &main_path).unwrap_or_else(|| main_existing.clone());
        let updated_main = super::schema_edit::update_main_rs(
            &base_main,
            &["models", "routes", "schema"],
            &oauth_entries,
        );
        plan.modify(main_path.clone(), updated_main);
        plan.push_revert(crate::generate::emit::Revert::RoutesEntries {
            path: main_path,
            entries: oauth_entries,
        });

        // ── docs/guide/oauth.md ────────────────────────────────────────────────
        let docs_dir = project_root.join("docs").join("guide");
        plan.create(
            docs_dir.join("oauth.md"),
            render_oauth_docs_file(backend, &oauth.providers, &user_table),
        );

        // ── Cargo.toml: add oauth2 feature to autumn-web ─────────────────────
        let cargo_toml_path = project_root.join("Cargo.toml");
        let cargo_existing = read_or_empty(&cargo_toml_path);
        // Build on the base plan's Cargo.toml edits, if any.
        let base_cargo = find_plan_content_for_path(&plan, &cargo_toml_path)
            .unwrap_or_else(|| cargo_existing.clone());
        let with_oauth2 = ensure_autumn_web_oauth2_feature(&base_cargo);
        if with_oauth2 != base_cargo {
            plan.modify(cargo_toml_path.clone(), with_oauth2);
        }
        plan.push_revert(crate::generate::emit::Revert::CargoAutumnWebFeature {
            path: cargo_toml_path,
            feature: "oauth2".to_owned(),
            owner_dir: Some(project_root.join("src").join("models")),
        });

        // ── autumn.toml OAuth provider stubs ───────────────────────────────────
        let autumn_toml_path = project_root.join("autumn.toml");
        if autumn_toml_path.exists() {
            let toml_existing = read_or_empty(&autumn_toml_path);
            let updated_toml = append_oauth_stubs_to_toml(&toml_existing, &oauth.providers);
            if updated_toml != toml_existing {
                plan.modify(autumn_toml_path.clone(), updated_toml);
            }
            plan.push_revert(crate::generate::emit::Revert::AuthOAuthProviderStubs {
                path: autumn_toml_path,
                providers: oauth.providers.clone(),
            });
        }
    }

    if passkeys {
        // ── webauthn_credentials collision check ───────────────────────────────
        // An existing `webauthn_credentials` table would make the migration fail. It is allowed
        // only when the auth table exists too: that is a re-run over our own output (`--force`, or
        // destroy recomputing this plan, #1048), where the schema append below is a no-op.
        let schema_for_check = project_root.join("src").join("schema.rs");
        let schema_existing_for_passkey = find_plan_content_for_path(&plan, &schema_for_check)
            .unwrap_or_else(|| read_or_empty(&schema_for_check));
        if schema_has_table(&schema_existing_for_passkey, "webauthn_credentials")
            && !schema_has_table(&schema_existing_for_passkey, &user_table)
        {
            return Err(GenerateError::InvalidName(
                name.to_owned(),
                "this project already defines a `webauthn_credentials` table, which \
                 `--passkeys` needs; rename or remove the existing table first."
                    .to_owned(),
            ));
        }

        // ── webauthn_credentials migration ─────────────────────────────────────
        // OAuth takes timestamp+1, so passkeys take +2 when both are requested.
        let passkey_offset: i64 = if oauth.providers.is_empty() { 1 } else { 2 };
        let passkey_ts_str: String = timestamp.parse::<i64>().map_or_else(
            |_| format!("{timestamp}{passkey_offset}"),
            |t| (t + passkey_offset).to_string(),
        );
        let mig_dir = project_root
            .join("migrations")
            .join(format!("{passkey_ts_str}_create_webauthn_credentials"));
        plan.create(
            mig_dir.join("up.sql"),
            render_passkey_migration_up(backend, &user_table),
        );
        plan.create(mig_dir.join("down.sql"), render_passkey_migration_down());

        // ── src/models/webauthn_credential.rs ─────────────────────────────────
        let models_dir = project_root.join("src").join("models");
        plan.create(
            models_dir.join("webauthn_credential.rs"),
            render_webauthn_credential_model_file(&user_table),
        );
        let model_mod_path = models_dir.join("mod.rs");
        let model_mod_base = find_plan_content_for_path(&plan, &model_mod_path)
            .unwrap_or_else(|| read_or_empty(&model_mod_path));
        plan.modify(
            model_mod_path.clone(),
            add_mod_declaration(&model_mod_base, "webauthn_credential"),
        );
        plan.push_revert(crate::generate::emit::Revert::ModDecl {
            path: model_mod_path,
            name: "webauthn_credential".to_owned(),
        });

        // ── src/schema.rs: webauthn_credentials table ─────────────────────────
        let schema_path = project_root.join("src").join("schema.rs");
        let schema_base = find_plan_content_for_path(&plan, &schema_path)
            .unwrap_or_else(|| read_or_empty(&schema_path));
        let wc_fields: Vec<super::dsl::Field> = [
            "user_id:i64",
            "credential_id:String",
            "credential_json:String",
            "name:String",
            "last_used_at:Option<NaiveDateTime>",
        ]
        .iter()
        .map(|t| super::dsl::parse_field(t).expect("webauthn credential field tokens are valid"))
        .collect();
        let updated_schema = append_schema_table(&schema_base, "webauthn_credentials", &wc_fields);
        plan.modify(schema_path.clone(), updated_schema);
        plan.push_revert(crate::generate::emit::Revert::SchemaTable {
            path: schema_path,
            table: "webauthn_credentials".to_owned(),
            expected_block: append_schema_table("", "webauthn_credentials", &wc_fields),
        });

        // ── src/routes/passkeys.rs ─────────────────────────────────────────────
        let routes_dir = project_root.join("src").join("routes");
        plan.create(
            routes_dir.join("passkeys.rs"),
            render_passkeys_routes_file(&pascal_name, &snake_name, &user_table, features.roles),
        );
        let route_mod_path = routes_dir.join("mod.rs");
        let route_mod_base = find_plan_content_for_path(&plan, &route_mod_path)
            .unwrap_or_else(|| read_or_empty(&route_mod_path));
        plan.modify(
            route_mod_path.clone(),
            add_mod_declaration(&route_mod_base, "passkeys"),
        );
        plan.push_revert(crate::generate::emit::Revert::ModDecl {
            path: route_mod_path,
            name: "passkeys".to_owned(),
        });

        // ── Register passkey routes in src/main.rs ─────────────────────────────
        let main_path = project_root.join("src").join("main.rs");
        let main_existing = std::fs::read_to_string(&main_path).map_err(|_| {
            GenerateError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("missing {}", main_path.display()),
            ))
        })?;
        let pk_entries = passkey_route_entries();
        let base_main =
            find_plan_content_for_path(&plan, &main_path).unwrap_or_else(|| main_existing.clone());
        let updated_main = super::schema_edit::update_main_rs(
            &base_main,
            &["models", "routes", "schema"],
            &pk_entries,
        );
        plan.modify(main_path.clone(), updated_main);
        plan.push_revert(crate::generate::emit::Revert::RoutesEntries {
            path: main_path,
            entries: pk_entries,
        });

        // ── tests/auth_passkeys.rs ─────────────────────────────────────────────
        let tests_dir = project_root.join("tests");
        plan.create(
            tests_dir.join("auth_passkeys.rs"),
            render_passkeys_tests_file(&pascal_name, &snake_name),
        );

        // ── docs/guide/passkeys.md ─────────────────────────────────────────────
        let docs_dir = project_root.join("docs").join("guide");
        plan.create(docs_dir.join("passkeys.md"), render_passkeys_docs_file());

        // ── autumn.toml: [auth.webauthn] stub ─────────────────────────────────
        let autumn_toml_path = project_root.join("autumn.toml");
        if autumn_toml_path.exists() {
            let toml_existing = find_plan_content_for_path(&plan, &autumn_toml_path)
                .unwrap_or_else(|| read_or_empty(&autumn_toml_path));
            let updated_toml = append_webauthn_stub_to_toml(
                &toml_existing,
                "localhost",
                "My App",
                "http://localhost:3000",
            );
            if updated_toml != toml_existing {
                plan.modify(autumn_toml_path.clone(), updated_toml);
            }
            plan.push_revert(crate::generate::emit::Revert::AuthWebauthnStub {
                path: autumn_toml_path,
            });
        }

        // ── Cargo.toml: add webauthn-rs dep + webauthn feature on autumn-web ───
        let cargo_toml_path = project_root.join("Cargo.toml");
        let base_cargo = find_plan_content_for_path(&plan, &cargo_toml_path)
            .unwrap_or_else(|| read_or_empty(&cargo_toml_path));
        let all_passkey_deps: Vec<(&str, &str)> = PASSKEY_EXTRA_DEPS.to_vec();
        // `encode_cred_id` needs `base64`'s `Engine` API; warn on a pin below 0.22.
        super::model::warn_if_existing_dep_below_version(&mut plan, &base_cargo, "base64", 0, 22);
        // The emitted passkey code uses the `webauthn-rs` 0.6 API.
        super::model::warn_if_existing_dep_below_version(
            &mut plan,
            &base_cargo,
            "webauthn-rs",
            0,
            6,
        );
        let with_deps = super::model::ensure_cargo_dependencies(&base_cargo, &all_passkey_deps);
        // `ensure_cargo_dependencies` skips an already-declared `webauthn-rs`; merge its features.
        let with_deps = ensure_webauthn_rs_features(&with_deps);
        let with_webauthn = ensure_autumn_web_webauthn_feature(&with_deps);
        if with_webauthn != base_cargo {
            plan.modify(cargo_toml_path.clone(), with_webauthn);
        }
        let passkey_models_owner_dir = project_root.join("src").join("models");
        let passkey_dep_names: Vec<String> = all_passkey_deps
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| !super::model::TEMPLATE_SHIPPED_CARGO_DEPS.contains(name))
            .map(str::to_owned)
            .collect();
        if !passkey_dep_names.is_empty() {
            plan.push_revert(crate::generate::emit::Revert::CargoDeps {
                path: cargo_toml_path.clone(),
                names: passkey_dep_names,
                owner_dir: passkey_models_owner_dir.clone(),
            });
        }
        plan.push_revert(crate::generate::emit::Revert::CargoAutumnWebFeature {
            path: cargo_toml_path,
            feature: "webauthn".to_owned(),
            owner_dir: Some(passkey_models_owner_dir),
        });
    }

    Ok(plan)
}

/// Extract the planned output content for a given path from the plan (last modify/create wins).
fn find_plan_content_for_path(plan: &Plan, path: &std::path::Path) -> Option<String> {
    use super::emit::Action;
    plan.actions
        .iter()
        .rev()
        .find(|a| a.path() == path)
        .and_then(|a| match a {
            Action::Create { contents, .. }
            | Action::Modify { contents, .. }
            | Action::CreateIfAbsent { contents, .. } => Some(contents.clone()),
            // Binary/verbatim files have no textual content to inspect.
            Action::CreateBytes { .. } => None,
        })
}

/// CLI entry point for `autumn generate auth <Name>` (no OAuth providers).
#[allow(dead_code)]
pub fn run(name: &str, flags: Flags) {
    run_with_options(
        name,
        flags,
        &AuthOAuthOptions::default(),
        AuthFeatures::default(),
    );
}

/// CLI entry point for `autumn generate auth <Name> --oauth <providers> [--totp] [--passkeys]`.
pub fn run_with_options(
    name: &str,
    flags: Flags,
    oauth: &AuthOAuthOptions,
    features: AuthFeatures,
) {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("Error: cannot determine current directory: {e}");
            std::process::exit(1);
        }
    };
    let timestamp = migration_timestamp(&cwd);
    let plan = plan_auth_full_ex(&cwd, name, &timestamp, oauth, features);
    match plan.and_then(|p| p.execute(flags)) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    }
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
